//! The output of nix for a locket's directory, the flake's `locket`: each locket, each host and
//! each app as nix evaluates them.

use std::collections::BTreeMap;

use schema::declaration::{Built, Platform, World};
use schema::nix::{Derivation, StorePath};
use schema::provider::dns::{self, Kind};
use schema::provider::machine::Ports;
use schema::{Hostname, Name};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::{Locket, SecretName, UserName};

/// The attribute `locket` of the locket's flake, as `nix eval --json` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Printed {
    /// Each locket's file as nix evaluates it, by the locket's name.
    pub lockets: BTreeMap<Name, Locket>,
    /// Each host as its configuration evaluates, keyed by the locket's name and then the host's.
    pub hosts: BTreeMap<Name, BTreeMap<Name, Evaluation>>,
    /// Each app's flake input, keyed by the locket's name and then the app's.
    pub apps: BTreeMap<Name, BTreeMap<Name, Input>>,
}

/// An app's flake input, as `lib.outputs` evaluates it.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// The input's source in the store, which contains the app's `world.wit` and
    /// `component.toml`.
    pub source: StorePath,
    /// The input's package `default` on each platform of a builder of the locket.
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    pub packages: BTreeMap<Platform, System>,
}

/// A host as its configuration evaluates.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evaluation {
    /// The name of its configuration in the flake's `nixosConfigurations` or
    /// `darwinConfigurations`.
    pub configuration: String,
    /// The host's system, with the toplevel's store path and derivation.
    pub system: System,
    /// The nix system string of the host's platform.
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
    /// The host's `locket.hostnames`, keyed by hostname.
    pub hostnames: BTreeMap<Hostname, HostnameOption>,
    /// The sealed files the host reads, keyed by name, each with the user who owns it, or `None`
    /// for a part's file.
    pub secrets: BTreeMap<SecretName, Option<UserName>>,
    /// The host's `locket.buckets`, keyed by name.
    pub buckets: BTreeMap<String, Bucket>,
    /// The ports the host's own firewall admits from any address.
    pub firewall: Ports,
}

/// A bucket in `locket.buckets`: the vendor whose provider creates it, the account it is created
/// in, and the directory from which the host's services read its access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    /// The vendor.
    pub vendor: Name,
    /// The account of the vendor.
    pub account: String,
    /// The directory in which `secrets` places the bucket's access.
    pub directory: String,
}

/// A store path and the derivation that builds it: a system's toplevel, or an app's package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct System {
    /// The store path.
    pub path: StorePath,
    /// The derivation.
    pub derivation: StorePath,
}

/// The value of the option `locket.hostnames.<hostname>`: each port on which the edge serves the
/// hostname, forwarded to a port of the host, and the hostname's records.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostnameOption {
    /// Each port of the host, keyed by the port on which the edge serves the hostname.
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    pub ports: BTreeMap<u16, u16>,
    /// The hostname's records.
    pub records: Vec<Record>,
}

/// A record that a module declares for a hostname.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The record's type.
    #[serde(rename = "type")]
    #[serde_as(as = "DisplayFromStr")]
    pub kind: Kind,
    /// The record's data, in the presentation format of its type.
    pub value: String,
}

impl Evaluation {
    /// Returns the host's system in the form the declaration contains.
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

    /// Returns each record that the host's modules declare for its hostnames, with the hostname.
    pub fn records(&self) -> impl Iterator<Item = (&Hostname, dns::Record)> {
        self.hostnames.iter().flat_map(|(name, hostname)| {
            hostname.records.iter().map(move |stated| {
                let record = dns::Record {
                    name: name.to_string(),
                    kind: stated.kind,
                    value: stated.value.clone(),
                };
                (name, record)
            })
        })
    }

    /// Returns each hostname the host serves on a port, with each port on which the edge serves
    /// it and the port of the host it forwards to.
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
    /// The output of the app's build, whose `component.wasm` is its WebAssembly, and the
    /// derivation that builds it.
    pub built: Built,
    /// The world declared by the app's `world.wit`.
    pub world: World,
    /// The text of the app's `component.toml`, or `None` if its flake has none.
    pub component: Option<String>,
}

/// The output of nix for the files: each host as it evaluates, keyed by its locket and then its
/// name, and each app of the deployed locket.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evaluated {
    /// Each host, keyed by its locket's name and then its own.
    pub hosts: BTreeMap<Name, BTreeMap<Name, Evaluation>>,
    /// Each app of the deployed locket, keyed by name.
    pub apps: BTreeMap<Name, Flake>,
}

impl Evaluated {
    /// Returns the host `host` of the locket `locket` as it evaluates, or `None` if nix did not
    /// output it.
    #[must_use]
    pub fn host(&self, locket: &Name, host: &Name) -> Option<&Evaluation> {
        self.hosts.get(locket)?.get(host)
    }
}
