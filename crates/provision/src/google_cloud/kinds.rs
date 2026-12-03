//! Google Cloud as an [`engine::Provider`](crate::engine::Provider): one account is one
//! project, and each kind of object a project holds is an [`engine::Kind`](crate::engine::Kind)
//! of its own file here.
//!
//! A project's file states its number and at most its cost export
//! ([`Project`](declaration::google_cloud::Project)): what each kind declares derives from the
//! locket's hosts that run in it, and the buckets its hosts state in it. The network, address,
//! firewall, service account, pool, provider, store bucket, host bucket, snapshot schedule and
//! instance kinds declare the locket's objects; the subnetwork, bucket, disk, image and staging
//! kinds declare nothing, so the plan deletes each object they hold.
//!
//! An object belongs to the locket its mark names. Each kind's `list` returns only the objects
//! the locket may act on: [`Key::Marked`] by the part of its name the locket derives, and
//! [`Key::Unmarked`] for an object of no mark ([`Client::sorted`]). An object of another locket
//! of the chain is left; one of a locket outside the chain fails the list, naming it; an
//! unmarked object Google made for a service of its own (a `goog-*` label, an instance group's
//! instance, a GKE or Kubernetes firewall rule) is a note and left.
//!
//! A kind is one file with one `impl Kind`, and one [`Kinds::with`] line in
//! [`GoogleCloud::kinds`].

use std::fmt;

use declaration::google_cloud::{Bucket as Stated, Project};
use p256::ecdsa::VerifyingKey;

use super::{Client, Host, Locket, federation};
use crate::engine::{Context, Held, Kind, Kinds, Listing, Provider, Refused};
use crate::http::{Call, Failure};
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
mod service_account;
mod staging;
mod store_bucket;
mod subnetwork;
#[cfg(test)]
mod tests;

pub(crate) use address::key as address_key;
pub use address::{Address, AddressState};
pub use bucket::Bucket;
pub use disk::Disk;
pub use firewall::{Firewall, FirewallState};
pub use host_bucket::HostBucket;
pub use image::Image;
pub use instance::{Instance, InstanceState};
pub use network::{Network, NetworkState};
pub use pool::{Pool, PoolState};
pub use provider::{PoolProvider, ProviderState};
pub use schedule::{ScheduleState, SnapshotSchedule};
pub use service_account::ServiceAccount;
pub use staging::{Staging, StagingState};
pub use store_bucket::{BucketState, StoreBucket};
pub use subnetwork::Subnetwork;

/// Google Cloud: a project's network, each of the locket's hosts' address, firewall rule,
/// snapshot schedule and instance, its store hosts' bucket and service account, the buckets its
/// hosts write to with the locket's pool and their providers, and what nothing declares.
#[derive(Debug, Clone, Copy)]
pub struct GoogleCloud;

/// Returns the locket whose objects the project of `cx` holds, and its hosts that run there,
/// whose names Compute and Cloud Storage take.
///
/// # Errors
///
/// [`Refused`] when the locket's hosts did not evaluate, a host's names are refused
/// ([`Locket::refused`]), or the service account's of a store host
/// ([`Locket::refused_account`]).
fn declared<'a>(cx: &Context<'a, GoogleCloud>) -> Result<(&'a Locket, Vec<&'a Host>), Refused> {
    let locket = cx.locket()?;
    let hosts: Vec<&Host> = locket.cloud(cx.account).collect();
    let owner = &locket.owner;
    if hosts.iter().any(|host| host.store)
        && let Some(refused) = owner.refused_account()
    {
        return Err(Refused::new(refused));
    }
    for host in &hosts {
        if let Some(refused) = owner.refused(cx.account, &host.name) {
            return Err(Refused::new(refused));
        }
    }
    Ok((owner, hosts))
}

impl Provider for GoogleCloud {
    const NAME: &'static str = "google-cloud";
    type Account = Project;
    type Client<'a> = Client<'a>;

    fn kinds() -> Kinds<GoogleCloud> {
        Kinds::new()
            .with::<Network>()
            .with::<Subnetwork>()
            .with::<Address>()
            .with::<Firewall>()
            .with::<ServiceAccount>()
            .with::<Pool>()
            .with::<PoolProvider>()
            .with::<StoreBucket>()
            .with::<HostBucket>()
            .with::<Bucket>()
            .with::<SnapshotSchedule>()
            .with::<Instance>()
            .with::<Disk>()
            .with::<Image>()
            .with::<Staging>()
    }

    fn reread(client: &Client<'_>) {
        client.reread();
    }
}

/// A bucket a host of the locket states in a project: its host, its name, the public key of the
/// host's key of its name, and the region it is created in.
struct Written<'a> {
    host: &'a str,
    name: &'a str,
    key: &'a VerifyingKey,
    region: String,
}

impl Written<'_> {
    /// Returns its key, `<host>/<name>`, which its provider and itself share.
    fn key(&self) -> Key {
        Key::Marked(format!("{}/{}", self.host, self.name))
    }

    /// Returns its subject, the id of its provider: `<host>-<name>`.
    fn subject(&self) -> String {
        federation::subject(self.host, self.name)
    }
}

/// Returns the buckets the locket's hosts state in the project of `cx`, each in its host's
/// region where the host is a cloud host of the project, and otherwise in that of the project's
/// first cloud host.
///
/// # Errors
///
/// [`Refused`] when the locket's hosts did not evaluate; the project holds no cloud host to place
/// a bucket of a host outside it; or a bucket's name is longer than Cloud Storage takes, the name
/// of a cloud host's staging bucket or of another bucket, or its provider's id or the pool's is
/// one IAM refuses.
fn written<'a>(cx: &Context<'a, GoogleCloud>) -> Result<Vec<Written<'a>>, Refused> {
    let (owner, hosts) = declared(cx)?;
    let locket = cx.locket()?;
    let mut names: std::collections::BTreeSet<String> = hosts
        .iter()
        .map(|host| owner.bucket(cx.account, &host.name))
        .collect();
    let mut written = Vec::new();
    for (host, declared) in &locket.hosts {
        let stated = (declared.requirements.buckets.iter())
            .filter(|(_, Stated { project, .. })| project == cx.account);
        for (name, _) in stated {
            let (host, name) = (host.as_str(), name.as_str());
            let key = declared.buckets.get(name);
            let refused = |why: String| {
                Refused::new(format!(
                    "invalid bucket `{name}` of host `{host}` in project `{}`: {why}",
                    cx.account
                ))
            };
            let stored = owner.stored(cx.account, host, name);
            if stored.len() > super::LONGEST {
                return Err(refused(format!(
                    "its name `{stored}` is longer than {} characters",
                    super::LONGEST
                )));
            }
            let subject = federation::subject(host, name);
            if let Some(why) = federation::refused("provider", &subject)
                .or_else(|| federation::refused("pool", &owner.pool()))
            {
                return Err(refused(why));
            }
            if !names.insert(stored.clone()) {
                return Err(refused(format!(
                    "its name `{stored}` is another bucket's of the locket"
                )));
            }
            let region = (hosts.iter())
                .find(|cloud| cloud.name == host)
                .or_else(|| hosts.first())
                .map(|cloud| cloud.zone.region().to_owned())
                .ok_or_else(|| {
                    refused(String::from(
                        "the project holds no cloud host whose region it takes",
                    ))
                })?;
            let key = key.ok_or_else(|| {
                refused(String::from("the host's key of its name is not derived"))
            })?;
            written.push(Written {
                host,
                name,
                key,
                region,
            });
        }
    }
    Ok(written)
}

/// What tells an object of a project from its siblings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    /// An object of the locket's mark, by the part of its name the locket derives: the host for
    /// a firewall rule, an instance or a staging, `<region>/<host>` for an address, the
    /// locket's name for its network, the account id for its service account, and the bucket's
    /// name.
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
    /// The provider's id of it.
    id: String,
    /// Its state.
    state: S,
}

impl Client<'_> {
    /// Returns the objects of kind `K` among `found` that the locket may act on, and a note of
    /// each Google made.
    ///
    /// An object of the locket's mark is held, when named as the locket names its own; one of a
    /// locket of its chain is left; one of any other locket fails the listing; an object of no
    /// mark is held as [`Key::Unmarked`], or noted when Google made it.
    ///
    /// # Errors
    ///
    /// [`Failure::Refused`] naming each object of a locket outside the chain.
    fn sorted<K>(&self, found: impl IntoIterator<Item = Found<K::State>>) -> Call<Listing<K>>
    where
        K: Kind<Key = Key>,
    {
        let mut listing = Listing::default();
        let mut foreign = Vec::new();
        for object in found {
            let Found {
                name,
                location,
                mark,
                google,
                own,
                id,
                state,
            } = object;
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
                Some(marked) if self.locket.chain.contains(marked) => {}
                Some(marked) => foreign.push(format!("`{name}` of locket `{marked}`")),
                None if google => listing.notes.push(format!("`{name}` is made by Google")),
                None => listing.held.push(Held {
                    key: Key::Unmarked { location, name },
                    id,
                    state,
                }),
            }
        }
        if foreign.is_empty() {
            Ok(listing)
        } else {
            Err(Failure::Refused(format!(
                "project `{}` holds objects of lockets outside this chain: {}",
                self.project,
                foreign.join(", ")
            )))
        }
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
