//! The file of a locket, `locket.nix` or `chain/<name>.nix`, as nix evaluates it.

use std::collections::BTreeMap;

use identity::{Credential, Names, RelayUrl, Root, Seed};
use schema::declaration::Platform;
use schema::{Hostname, Name};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::UserName;

/// A locket as its file configures it. Nix's options have checked its shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locket {
    pub name: Name,
    pub storage: Option<Storage>,
    /// The hostname at which the locket's relay is served, or `None` to use only iroh's.
    pub relay: Option<Hostname>,
    pub builder: Option<Name>,
    pub database: Option<Name>,
    pub proxy: Option<Name>,
    pub hosts: BTreeMap<Name, Host>,
    pub apps: BTreeMap<Name, App>,
    /// The accounts of each provider: the resources that each one's options mean, by name, with their settings.
    pub accounts: BTreeMap<Name, BTreeMap<String, BTreeMap<String, serde_json::Value>>>,
}

/// A host, `hosts.<host>`.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
    /// What makes the host's machine, or `None` for a machine a person installs.
    pub machine: Option<Machine>,
    pub users: Vec<UserName>,
}

/// What keeps the locket's events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Storage {
    /// `file:///<folder>` on the database's host, or a bucket's, `<scheme>://<bucket>`.
    pub address: String,
    /// What makes the bucket.
    pub bucket: Option<Bucket>,
}

/// What makes the locket's bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    pub provider: Name,
    /// The account.
    pub place: String,
    /// What the audience of each host's token begins with ([`schema::declaration::Storage`]).
    pub audience: String,
    /// The provider's own options.
    pub settings: serde_json::Value,
}

/// What makes a host's machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    pub provider: Name,
    /// An account of the provider's, or the host whose machines it makes.
    pub place: String,
    /// The provider's own options.
    pub settings: serde_json::Value,
}

/// An app, `apps.<app>`: the flake input of its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub hosts: Vec<Name>,
    pub hostnames: Vec<Hostname>,
}

impl Locket {
    /// Returns the URL of the locket's relay, served at its [`relay`](Locket::relay).
    #[must_use]
    pub fn relay_url(&self) -> Option<RelayUrl> {
        self.relay.as_ref().map(relay)
    }

    /// Returns the credential of `host`, which is on its disk before its first start.
    #[must_use]
    pub fn credential(&self, root: &Seed<Root>, host: &Name) -> Credential<identity::Host> {
        let names = Names {
            locket: self.name.clone(),
            host: host.clone(),
        };
        Credential::new(root, names, self.relay_url())
    }
}

pub(crate) const BUILDER: Name = Name::from_static("builder");

/// Returns the URL of the relay served at `hostname`.
pub(crate) fn relay(hostname: &Hostname) -> RelayUrl {
    format!("https://{hostname}/")
        .parse()
        .expect("a hostname is a URL's host")
}
