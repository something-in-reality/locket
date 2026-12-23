//! What nix prints of a locket's flake.

use std::collections::BTreeMap;

use schema::declaration::{self, Built, Digest, Forward, Platform, Ports};
use schema::dns::Record;
use schema::nix::{Derivation, StorePath};
use schema::{Hostname, Name};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::{Definition, Locket, SecretName, UserName};

/// The attribute `locket` of the locket's flake, as `nix eval --json` prints it.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Printed {
    /// The format of the declarations that the release of locket which the files lock makes.
    pub format: u32,
    pub locket: Locket,
    pub hosts: BTreeMap<Name, Evaluation>,
    pub apps: BTreeMap<Name, Input>,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    pub images: BTreeMap<Platform, Image>,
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

/// An app's flake input, as `lib.outputs` evaluates it.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub source: StorePath,
    pub package: System,
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
}

/// A host as its configuration evaluates.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evaluation {
    pub system: System,
    #[serde_as(as = "DisplayFromStr")]
    pub platform: Platform,
    pub hostnames: BTreeMap<Hostname, Vec<Record>>,
    #[serde_as(as = "BTreeMap<_, BTreeMap<DisplayFromStr, _>>")]
    pub serve: BTreeMap<Hostname, BTreeMap<u16, Forward>>,
    pub secrets: BTreeMap<SecretName, Sealed>,
    /// The host's `locket.derivedSecrets`.
    pub derived: BTreeMap<SecretName, Sealed>,
    pub buckets: BTreeMap<String, Bucket>,
    /// The ports the host's own firewall admits from any address.
    pub firewall: Ports,
}

/// A file of `locket.secrets` or `locket.derivedSecrets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sealed {
    /// The user who owns the file, or `None` for a part's file.
    pub owner: Option<UserName>,
    pub path: String,
}

/// A bucket in `locket.buckets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    pub vendor: Name,
    pub account: String,
}

/// A store path and the derivation that builds it: a system's toplevel, or an app's package.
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

/// An app as nix builds it, whose output has its `component.wasm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flake {
    pub built: Built,
    pub definition: Definition,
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
