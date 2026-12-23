//! The file of a locket, `locket.nix` or `chain/<name>.nix`, as nix evaluates it.

use std::collections::BTreeMap;

use identity::{Credential, Names, RelayUrl, Root, Seed};
use schema::declaration::Platform;
use schema::{Hostname, Name, ParseError};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::UserName;

type Options = serde_json::Map<String, serde_json::Value>;

/// A locket as its file configures it. Nix's options have checked its shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locket {
    pub name: Name,
    /// The URL of what keeps the locket's events: `gs://<bucket>`, or `file:///<folder>` on the database's
    /// host.
    pub storage: Option<String>,
    /// The hostname at which the locket's relay is served, or `None` to use only iroh's.
    pub relay: Option<Hostname>,
    pub builder: Option<Name>,
    pub database: Option<Name>,
    pub proxy: Option<Name>,
    pub hosts: BTreeMap<Name, Host>,
    pub apps: BTreeMap<Name, App>,
    pub accounts: BTreeMap<Name, BTreeMap<String, serde_json::Value>>,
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

/// What makes a host's machine, written `{ <vendor> = { … }; }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<Name, Options>", into = "BTreeMap<Name, Options>")]
pub struct Machine {
    pub vendor: Name,
    pub at: At,
    pub settings: Options,
}

/// Where a vendor makes a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum At {
    Account(String),
    Host(Name),
}

impl At {
    pub(crate) fn place(&self) -> &str {
        match self {
            At::Account(account) => account,
            At::Host(host) => host.as_str(),
        }
    }
}

impl TryFrom<BTreeMap<Name, Options>> for Machine {
    type Error = ParseError;

    fn try_from(vendors: BTreeMap<Name, Options>) -> Result<Machine, ParseError> {
        let refused = || {
            let options = serde_json::to_string(&vendors).unwrap_or_default();
            ParseError::new("machine: one vendor, with its `account` or `host`", options)
        };
        let mut entries = vendors.iter();
        let (Some((vendor, options)), None) = (entries.next(), entries.next()) else {
            return Err(refused());
        };
        let mut settings = options.clone();
        let named = ["account", "host"].map(|option| match settings.remove(option) {
            Some(serde_json::Value::String(name)) => Some(name),
            _ => None,
        });
        let at = match named {
            [Some(account), None] => At::Account(account),
            [None, Some(host)] => At::Host(host.parse().map_err(|_| refused())?),
            _ => return Err(refused()),
        };
        Ok(Machine {
            vendor: vendor.clone(),
            at,
            settings,
        })
    }
}

impl From<Machine> for BTreeMap<Name, Options> {
    fn from(machine: Machine) -> BTreeMap<Name, Options> {
        let mut options = machine.settings;
        let (option, name) = match machine.at {
            At::Account(account) => ("account", account),
            At::Host(host) => ("host", host.to_string()),
        };
        options.insert(option.to_owned(), name.into());
        BTreeMap::from([(machine.vendor, options)])
    }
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
