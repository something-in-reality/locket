//! Google Cloud as an [`engine::Provider`]: one account is one project, and each kind of object
//! a project holds for its locket is an [`engine::Kind`] of its own file here.
//!
//! The project's file is its [`Account`]: the locket, its hosts that run in the project, and
//! optionally the APIs' endpoints. A project declares nothing of its own, so what each kind
//! declares derives from the hosts; the file is written by the caller that read the locket, as
//! TOML through [`Account`]'s `Serialize`.
//!
//! An object belongs to the locket its mark names ([`mark`]). Each kind's `list` returns only the
//! objects the locket may act on, [`Key::Marked`] by the part of its name the locket derives
//! and [`Key::Unmarked`] for an object of no mark, which nothing declares, so the plan deletes
//! it. An object of another locket of the chain is left; one of a locket outside the chain fails
//! the list, naming it; an unmarked object Google made for a service of its own (a `goog-*`
//! label, an instance group's instance, a GKE or Kubernetes firewall rule) is a note and left.
//!
//! Image staging is not a kind: an instance's `create` stages and imports its disks, and deletes
//! what it staged ([`Client::insert_instance`]).
//!
//! A kind is one file with one `impl Kind`, and one [`Kinds::with`] line in
//! [`GoogleCloud::kinds`].

use std::fmt;

use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};

use super::{COMPUTE, Client, Host, IAM, Locket, STORAGE};
use crate::engine::{Kind, Kinds, Listing, Provider, Refused};
use crate::http::{Call, Failure};
use crate::mark;

mod address;
mod firewall;
mod instance;
mod network;
#[cfg(test)]
mod tests;

pub use address::{Address, AddressState};
pub use firewall::{Firewall, FirewallState};
pub use instance::{Instance, InstanceState};
pub use network::{Network, NetworkState};

/// Google Cloud: a project's network, and each of the locket's hosts' address, firewall rule and
/// instance.
#[derive(Debug, Clone, Copy)]
pub struct GoogleCloud;

/// A project's file.
///
/// The token of the provider, `accounts/google-cloud/token.secret`, is a service account's key as
/// JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// The locket whose objects the project holds.
    pub locket: Locket,
    /// The locket's hosts that run in the project.
    #[serde(default)]
    pub hosts: Vec<Host>,
    /// The APIs' endpoints.
    #[serde(default)]
    pub endpoints: Endpoints,
}

/// The base URLs of the APIs a project is read and changed through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Endpoints {
    /// Compute Engine's.
    pub compute: String,
    /// Cloud Storage's JSON API, ending in `/`.
    pub storage: String,
    /// IAM's, ending in `/`.
    pub iam: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            compute: COMPUTE.to_owned(),
            storage: STORAGE.to_owned(),
            iam: IAM.to_owned(),
        }
    }
}

impl Account {
    /// Returns the locket's hosts in the project, whose names Compute and Cloud Storage take.
    ///
    /// # Errors
    ///
    /// [`Refused`] when a host's names are refused ([`Locket::refused`]), or the service account's
    /// of a store host ([`Locket::refused_account`]).
    fn declared(&self, project: &str) -> Result<&[Host], Refused> {
        if self.hosts.iter().any(|host| host.store)
            && let Some(refused) = self.locket.refused_account()
        {
            return Err(Refused::new(refused));
        }
        for host in &self.hosts {
            if let Some(refused) = self.locket.refused(project, &host.name) {
                return Err(Refused::new(refused));
            }
        }
        Ok(&self.hosts)
    }
}

impl Provider for GoogleCloud {
    const NAME: &'static str = "google-cloud";
    type Account = Account;
    type Client = Client<'static>;

    /// Opens the project with the service account key `token`, with no source of hosts' disks.
    ///
    /// # Errors
    ///
    /// [`Failure::Refused`] when `token` is not a service account's key as JSON.
    fn open(project: &str, file: &Account, token: SecretString) -> Call<Client<'static>> {
        let Endpoints {
            compute,
            storage,
            iam,
        } = &file.endpoints;
        Client::with_endpoints(
            project,
            file.locket.clone(),
            token.expose_secret(),
            (compute, storage, iam),
            None,
        )
    }

    fn kinds() -> Kinds<GoogleCloud> {
        Kinds::new()
            .with::<Network>()
            .with::<Address>()
            .with::<Firewall>()
            .with::<Instance>()
    }
}

/// What tells an object of a project from its siblings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    /// An object of the locket's mark, by the part of its name the locket derives: the host for
    /// a firewall rule or an instance, `<region>/<host>` for an address, and the locket's name
    /// for its network.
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
    /// Its description, which holds the mark.
    description: Option<String>,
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
                description,
                google,
                own,
                id,
                state,
            } = object;
            match description.as_deref().and_then(mark::id) {
                Some(marked) if marked == self.locket.id => {
                    if let Some(own) = own {
                        listing.held.push(crate::engine::Held {
                            key: Key::Marked(own),
                            id,
                            state,
                        });
                    }
                }
                Some(marked) if self.locket.chain.contains(marked) => {}
                Some(marked) => foreign.push(format!("`{name}` of locket `{marked}`")),
                None if google => listing.notes.push(format!("`{name}` is made by Google")),
                None => listing.held.push(crate::engine::Held {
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
