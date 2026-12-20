//! The output of nix for a locket's directory, the flake's `locket`: each locket, each host and
//! each app as nix evaluates them.

use std::collections::{BTreeMap, BTreeSet};

use schema::declaration::{Built, Forward, Platform};
use schema::edge::Destination;
use schema::nix::{Derivation, StorePath};
use schema::provider::dns::{self, Kind};
use schema::provider::machine::Ports;
use schema::{Hostname, Name};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::{Definition, Locket, SecretName, UserName};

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

impl Printed {
    /// Returns the host `host` of the locket `locket` as it evaluates, or `None` if nix did not
    /// output it.
    #[must_use]
    pub fn host(&self, locket: &Name, host: &Name) -> Option<&Evaluation> {
        self.hosts.get(locket)?.get(host)
    }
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
    /// The host's system, with the toplevel's store path and derivation.
    pub system: System,
    /// The nix system string of the host's platform.
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
    /// The records of the host's `locket.hostnames`, keyed by hostname.
    pub hostnames: BTreeMap<Hostname, Vec<Record>>,
    /// The host's `locket.serve`: each hostname its modules serve, with each public port on which
    /// the edges serve it and how they forward it.
    #[serde_as(as = "BTreeMap<_, BTreeMap<DisplayFromStr, _>>")]
    pub serve: BTreeMap<Hostname, BTreeMap<u16, Forward>>,
    /// The host's `locket.egress`: each unit of its software that reaches the internet through
    /// the edge's proxy, with the destinations it may reach.
    #[serde_as(as = "BTreeMap<_, BTreeSet<DisplayFromStr>>")]
    pub egress: BTreeMap<Name, BTreeSet<Destination>>,
    /// The sealed files the host reads, keyed by name.
    pub secrets: BTreeMap<SecretName, Sealed>,
    /// The secrets the host reads that the key derives for it, keyed by name
    /// (`locket.derivedSecrets`).
    pub derived: BTreeMap<SecretName, Sealed>,
    /// The host's `locket.buckets`, keyed by name.
    pub buckets: BTreeMap<String, Bucket>,
    /// The path below the secrets directory at which the host's `nix-darwin` places the
    /// credential of each of its guests, keyed by the guest.
    pub credentials: BTreeMap<Name, String>,
    /// The ports the host's own firewall admits from any address.
    pub firewall: Ports,
}

/// A file of `locket.secrets` or `locket.derivedSecrets`, which the host's sealed files contain:
/// the user who owns it, and where it is placed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sealed {
    /// The user who owns the file, or `None` for a part's file.
    pub owner: Option<UserName>,
    /// The file's path below the secrets directory.
    pub path: String,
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
    /// The directory in which `nixos` or `nix-darwin` places the bucket's access.
    pub directory: String,
    /// The directory's path below the secrets directory.
    pub path: String,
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
        self.hostnames.iter().flat_map(|(name, records)| {
            records.iter().map(move |declared| {
                let record = dns::Record {
                    name: name.to_string(),
                    kind: declared.kind,
                    value: declared.value.clone(),
                };
                (name, record)
            })
        })
    }
}

/// An app as nix builds it on the platform it is built on: the output of its build, whose
/// `component.wasm` is its WebAssembly, with the derivation that builds it, and the definition in
/// its flake input's source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flake {
    /// The output of the app's build and the derivation that builds it.
    pub built: Built,
    /// The app's world and `component.toml`.
    pub definition: Definition,
}
