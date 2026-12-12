//! What nix states of the locket's files: the attribute `locket` of the locket's flake, as
//! `lib.outputs` returns it, and each app's flake.
//!
//! `nix eval --json <directory>#locket` prints [`Printed`]: each locket's file as nix read it
//! ([`Read`]), which [`Files::parse`](crate::Files::parse) reads the rules of, and each host as
//! its configuration evaluates ([`Evaluation`]). An app's flake is evaluated on its own
//! ([`Flake`]).

use std::collections::BTreeMap;

use schema::declaration::{Built, Platform, World};
use schema::nix::{Derivation, StorePath};
use schema::provider::dns::{Kind, Record};
use schema::provider::machine::Ports;
use schema::{Hostname, Name};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::{Error, SecretName, UserName};

/// The attribute `locket` of the locket's flake, as `nix eval --json` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Printed {
    /// Each locket's file as nix read it, by the locket's name.
    pub lockets: BTreeMap<String, Read>,
    /// Each host as its configuration evaluates, by the locket's name and then the host's.
    pub hosts: BTreeMap<String, BTreeMap<String, Evaluation>>,
}

/// A locket's file as nix read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Read {
    /// Its path in the locket's directory: `locket.toml`, or `chain/<name>.toml`.
    pub file: String,
    /// The file as `builtins.fromTOML` read it.
    pub stated: serde_json::Value,
}

/// A host as its configuration evaluates.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evaluation {
    /// The name of its configuration in the flake's `nixosConfigurations` or
    /// `darwinConfigurations`.
    pub configuration: String,
    /// Its system: the toplevel's store path and derivation.
    pub system: System,
    /// Nix's system of its platform.
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
    /// Its `locket.hostnames`, by hostname.
    pub hostnames: BTreeMap<Hostname, HostnameOption>,
    /// The sealed files it reads, by name, each with the user who owns it, or `None` for a part's.
    pub secrets: BTreeMap<SecretName, Option<UserName>>,
    /// Its `locket.buckets`, by name.
    pub buckets: BTreeMap<String, Bucket>,
    /// The ports its own firewall admits from anywhere.
    pub firewall: Ports,
}

/// A bucket of `locket.buckets`: the vendor whose provider makes it, the account it is made in,
/// and the directory the host's services read its access from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    /// The vendor.
    pub vendor: Name,
    /// The account of the vendor.
    pub account: String,
    /// The directory `secrets` places its access in.
    pub directory: String,
}

/// A system's toplevel: its store path, and the derivation that makes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct System {
    /// The store path.
    pub path: StorePath,
    /// The derivation.
    pub derivation: StorePath,
}

/// The value of the option `locket.hostnames.<hostname>`: each port the edge serves the hostname
/// on, forwarded to a port of the host, and the records it carries.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostnameOption {
    /// Each port of the host, by the port the edge serves the hostname on.
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    pub ports: BTreeMap<u16, u16>,
    /// The records it carries.
    pub records: Vec<Stated>,
}

/// A record a module states of a hostname.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stated {
    /// Its type.
    #[serde(rename = "type")]
    #[serde_as(as = "DisplayFromStr")]
    pub kind: Kind,
    /// Its data, in its type's presentation format.
    pub value: String,
}

impl Evaluation {
    /// Returns its system as the declaration states it.
    #[must_use]
    pub fn built(&self) -> Built {
        Built {
            path: self.system.path.clone(),
            derivation: Derivation {
                path: self.system.derivation.clone(),
                platform: self.platform,
            },
        }
    }

    /// Returns each record its modules state, of each of its hostnames, with the hostname.
    pub fn records(&self) -> impl Iterator<Item = (&Hostname, Record)> {
        self.hostnames.iter().flat_map(|(name, hostname)| {
            hostname.records.iter().map(move |stated| {
                let record = Record {
                    name: name.to_string(),
                    kind: stated.kind,
                    value: stated.value.clone(),
                };
                (name, record)
            })
        })
    }

    /// Returns each hostname it serves on a port, with each port the edge serves it on and the
    /// port of the host that reaches.
    pub fn served(&self) -> impl Iterator<Item = (&Hostname, &BTreeMap<u16, u16>)> {
        let served = self.hostnames.iter();
        served
            .filter(|(_, hostname)| !hostname.ports.is_empty())
            .map(|(name, hostname)| (name, &hostname.ports))
    }
}

/// An app's flake, as nix evaluates it on the platform it is built on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flake {
    /// Its flake reference, locked to the revision evaluated.
    pub locked: String,
    /// Its build's output, whose `component.wasm` is its WebAssembly, and the derivation that
    /// makes it.
    pub built: Built,
    /// The world its `world.wit` states.
    pub world: World,
    /// The text of its `component.toml`; `None` where its flake has none.
    pub component: Option<String>,
}

/// What nix states of the files: each host as it evaluates, by its locket and then its name, and
/// each app of the locket deployed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evaluated {
    /// Each host, by its locket's name and then its own.
    pub hosts: BTreeMap<Name, BTreeMap<Name, Evaluation>>,
    /// Each app of the locket deployed, by name.
    pub apps: BTreeMap<Name, Flake>,
}

impl Evaluated {
    /// Returns the hosts of `printed`, with no app.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Grammar`] for a locket or a host whose name is no [`Name`].
    pub fn hosts(printed: &Printed) -> Result<Evaluated, Error> {
        let named = |text: &str| {
            text.parse::<Name>()
                .map_err(|error| Error::Grammar(error.to_string()))
        };
        let mut hosts = BTreeMap::new();
        for (locket, of) in &printed.hosts {
            let mut evaluated = BTreeMap::new();
            for (host, evaluation) in of {
                evaluated.insert(named(host)?, evaluation.clone());
            }
            hosts.insert(named(locket)?, evaluated);
        }
        Ok(Evaluated {
            hosts,
            apps: BTreeMap::new(),
        })
    }

    /// Returns the host `host` of the locket `locket` as it evaluates; `None` where nix stated
    /// none.
    #[must_use]
    pub fn host(&self, locket: &Name, host: &Name) -> Option<&Evaluation> {
        self.hosts.get(locket)?.get(host)
    }
}
