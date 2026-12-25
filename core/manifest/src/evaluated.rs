//! What nix prints of a locket's flake.

use std::collections::{BTreeMap, BTreeSet};

use schema::declaration::{self, Built, Digest, Forward, Platform, Ports, World};
use schema::dns::Record;
use schema::nix::{Boots, Derivation, StorePath};
use schema::{Hostname, Name, Retention, TopicName};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::{Locket, SecretFile};

/// A locket of the directory's flake, as `nix eval --json` prints it.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Printed {
    /// The format of the declarations that the release of locket which the files lock makes.
    pub format: u32,
    pub locket: Locket,
    /// The file of the token of each provider whose accounts the locket has.
    pub tokens: BTreeMap<Name, SecretFile>,
    /// Each file that a locket of the directory reads.
    pub sealed: BTreeSet<SecretFile>,
    pub hosts: BTreeMap<Name, Evaluation>,
    pub components: BTreeMap<Name, Component>,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    pub images: BTreeMap<Platform, Image>,
}

/// The version of each component in the system of each host.
pub type Versions = BTreeMap<Name, BTreeMap<Name, StorePath>>;

impl Printed {
    #[must_use]
    pub fn versions(&self) -> Versions {
        let hosts = self.hosts.iter();
        let versions =
            hosts.map(|(host, evaluation)| (host.clone(), evaluation.components.clone()));
        versions.collect()
    }
}

/// The published image of a platform, as the locket's release locks it.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    pub url: String,
    #[serde_as(as = "DisplayFromStr")]
    pub hash: Digest,
}

impl From<&Image> for declaration::Image {
    fn from(image: &Image) -> declaration::Image {
        declaration::Image {
            url: image.url.clone(),
            digest: image.hash,
        }
    }
}

/// What every host knows of a component, as the systems of its hosts configure it.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// The hosts whose systems have it.
    pub hosts: Vec<Name>,
    pub hostnames: Vec<Hostname>,
    pub world: World,
    #[serde_as(as = "BTreeMap<_, DisplayFromStr>")]
    pub topics: BTreeMap<TopicName, Retention>,
    /// Whether the accounts of the component, a provider, are the zones of the locket's DNS records.
    pub zones: bool,
}

/// A host as its configuration evaluates.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evaluation {
    pub system: System,
    /// The file of each component, `/etc/locket/components/<component>.json`.
    pub components: BTreeMap<Name, StorePath>,
    /// `None` for a Mac.
    pub boots: Option<Boots>,
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
    pub records: BTreeMap<Hostname, Vec<Record>>,
    #[serde_as(as = "BTreeMap<_, BTreeMap<DisplayFromStr, _>>")]
    pub serve: BTreeMap<Hostname, BTreeMap<u16, Forward>>,
    /// Each sealed file, by the path at which the host opens it, below its secrets directory.
    pub secrets: BTreeMap<String, SecretFile>,
    /// The ports the host's own firewall admits from any address.
    pub firewall: Ports,
    /// What the host's modules warn of.
    pub warnings: Vec<String>,
}

/// The store path of a system's toplevel, and the derivation that builds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct System {
    pub path: StorePath,
    pub derivation: StorePath,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    // A flake check pins that nix prints this file.
    #[test]
    fn what_nix_prints_of_a_locket_is_read() {
        let text = include_str!("../../../nix/checks/fixture/locket.json");
        serde_json::from_str::<Printed>(text).expect("each type has the fields that nix prints");
    }
}
