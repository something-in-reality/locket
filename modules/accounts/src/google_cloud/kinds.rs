//! Google Cloud as an engine provider: one account is one project, and each kind of object a
//! project holds is an engine kind of its own file here.
//!
//! What each kind declares derives from the locket's mapping ([`crate::locket`]): its hosts
//! whose machine runs in the project and the buckets it holds there. The network, address,
//! firewall, pool, provider, host bucket and snapshot schedule kinds declare the locket's
//! objects; the subnetwork, bucket, disk, image and staging kinds declare nothing, so the plan
//! deletes each object they hold. The instance kind is the driver's ([`Compute`](crate::Compute)),
//! which reads and changes instances through it, and is no kind of the provider's plan.
//!
//! An object belongs to the locket its mark names. Each kind's `list` returns only the objects
//! the locket may act on: [`Key::Marked`] by the part of its name the locket derives, and
//! [`Key::Unmarked`] for an object of no mark ([`Client::sorted`]). An object another locket
//! marks is never changed or deleted, and a declared object at its name is refused; an unmarked
//! object Google made for a service of its own (a `goog-*` label, an instance group's instance, a
//! GKE or Kubernetes firewall rule) is a note and left.

use std::fmt;

use super::{Client, Host, Locket, Project};
use crate::engine::{Context, Held, Kind, Kinds, Listing, Provider, Refused};
use crate::http::Call;
use crate::locket::Written;
use crate::mark;

mod address;
mod bucket;
mod disk;
mod firewall;
mod host_bucket;
mod image;
mod instance;
mod network;
mod pool;
mod provider;
mod schedule;
mod staging;
mod subnetwork;
#[cfg(test)]
mod tests;

pub(crate) use address::Address;
#[cfg(test)]
pub(crate) use address::AddressState;
pub(crate) use address::key as address_key;
use bucket::Bucket;
use disk::Disk;
use firewall::Firewall;
use host_bucket::HostBucket;
use image::Image;
pub(crate) use instance::{Instance, InstanceState, REPORTED};
use network::Network;
use pool::Pool;
use provider::PoolProvider;
use schedule::SnapshotSchedule;
use staging::Staging;
use subnetwork::Subnetwork;

/// Google Cloud: a project's network, each of the locket's hosts' address, firewall rule and
/// snapshot schedule, the buckets its hosts write to with the locket's pool and their providers,
/// and what nothing declares.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GoogleCloud;

/// Returns the locket whose objects the project of `cx` holds, and its hosts that run there.
///
/// # Errors
///
/// None: the mapping refused what Compute and Cloud Storage would.
fn declared<'a>(cx: &Context<'a, GoogleCloud>) -> Result<(&'a Locket, Vec<&'a Host>), Refused> {
    let locket = cx.locket();
    Ok((&locket.owner, locket.hosts(cx.account).collect()))
}

impl Provider for GoogleCloud {
    const NAME: &'static str = "google-cloud";
    const WIDTH: usize = 4;
    type Account = Project;
    type Client<'a> = Client;

    fn kinds() -> Kinds<GoogleCloud> {
        Kinds::new()
            .with::<Network>()
            .with::<Subnetwork>()
            .with::<Address>()
            .with::<Firewall>()
            .with::<Pool>()
            .with::<PoolProvider>()
            .with::<HostBucket>()
            .with::<Bucket>()
            .with::<SnapshotSchedule>()
            .with::<Disk>()
            .with::<Image>()
            .with::<Staging>()
    }

    fn reread(client: &Client) {
        client.reread();
    }
}

/// Returns the key of `bucket`, `<host>/<name>`, which its provider and itself share.
fn written_key(bucket: &Written) -> Key {
    Key::Marked(format!("{}/{}", bucket.host, bucket.name))
}

/// Returns the buckets the locket's hosts' services write in the project of `cx`.
///
/// # Errors
///
/// None: the mapping refused what Cloud Storage and IAM would.
fn written<'a>(cx: &Context<'a, GoogleCloud>) -> Result<Vec<&'a Written>, Refused> {
    Ok(cx.locket().written(cx.account).collect())
}

/// What tells an object of a project from its siblings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    /// An object of the locket's mark, by the part of its name the locket derives: the host for
    /// a firewall rule, an instance, a snapshot schedule or a staging, `<region>/<host>` for an
    /// address, the locket's name for its network, the pool's id for its pool, and
    /// `<host>/<name>` for a host's bucket and its provider.
    Marked(String),
    /// An object of no mark, by its region or zone, `None` for a global object, and its name.
    Unmarked {
        /// Its region or zone.
        location: Option<String>,
        /// Its name.
        name: String,
    },
}

impl fmt::Display for Key {
    /// Writes a marked object's part of its name, and an unmarked one as
    /// `undeclared/<location>/<name>`, its location where it has one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Marked(key) => f.write_str(key),
            Key::Unmarked {
                location: Some(location),
                name,
            } => write!(f, "undeclared/{location}/{name}"),
            Key::Unmarked {
                location: None,
                name,
            } => write!(f, "undeclared/{name}"),
        }
    }
}

impl Key {
    /// Returns the host of an address's, firewall rule's or instance's marked key.
    fn host(&self) -> &str {
        match self {
            Key::Marked(key) => key.rsplit('/').next().unwrap_or(key),
            Key::Unmarked { name, .. } => name,
        }
    }
}

/// An object of a project as its list gives it, before its mark decides what is done with it.
/// Its provider's id is `<location>/<name>`, or its name for a global object.
struct Found<S> {
    /// Its name.
    name: String,
    /// Its region or zone; `None` for a global object.
    location: Option<String>,
    /// The id of the locket its mark names, when marked.
    mark: Option<String>,
    /// Whether Google made it for a service of its own.
    google: bool,
    /// The part of its name the locket derives, when it is named as the locket names its own.
    own: Option<String>,
    /// Its state.
    state: S,
}

impl Client {
    /// Returns the objects of kind `K` among `found` that the locket may act on, and a note of
    /// each Google made.
    ///
    /// An object of the locket's mark is held, when named as the locket names its own; one
    /// another locket marks is left; an object of no mark is held as [`Key::Unmarked`], or noted
    /// when Google made it.
    fn sorted<K>(&self, found: impl IntoIterator<Item = Found<K::State>>) -> Call<Listing<K>>
    where
        K: Kind<Key = Key>,
    {
        let mut listing = Listing::default();
        for object in found {
            let Found {
                name,
                location,
                mark,
                google,
                own,
                state,
            } = object;
            let id = location
                .as_ref()
                .map_or_else(|| name.clone(), |at| format!("{at}/{name}"));
            match mark.as_deref() {
                Some(marked) if marked == self.locket.id => {
                    if let Some(own) = own {
                        listing.held.push(Held {
                            key: Key::Marked(own),
                            id,
                            state,
                        });
                    }
                }
                Some(marked) => {
                    if let Some(own) = own {
                        listing.foreign.push((Key::Marked(own), marked.to_owned()));
                    }
                }
                None if google => listing.notes.push(format!("`{name}` is made by Google")),
                None => listing.held.push(Held {
                    key: Key::Unmarked { location, name },
                    id,
                    state,
                }),
            }
        }
        Ok(listing)
    }
}

/// Returns the name of the last segment of `link`'s scope: the region or zone of an object whose
/// scope Compute gives as a URL or an aggregated list's `regions/<region>` key.
fn location(link: Option<&str>, scope: &str) -> String {
    super::last(link.unwrap_or(scope)).to_owned()
}

/// Returns the id of the locket `description` marks an object of, when it is a mark.
fn marked(description: Option<&str>) -> Option<String> {
    description.and_then(mark::id).map(str::to_owned)
}

/// Returns whether a key of `labels` says Google made the object for a service of its own.
fn google<'a>(mut labels: impl Iterator<Item = &'a String>) -> bool {
    labels.any(|label| label.starts_with("goog-"))
}
