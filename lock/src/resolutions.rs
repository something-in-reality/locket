//! The resolutions: everything a build cannot derive from the tree. Authoring
//! mints the identity cards from the cluster seed and resolves the pins;
//! verification lifts both from the committed lock, so a build without a seed
//! re-authors byte for byte.

use std::collections::BTreeMap;

use anyhow::Result;
use identity::{EndpointId, Name, Seed};
use serde::{Deserialize, Serialize};

use crate::{Cluster, Hash, Rev};

/// The belmont that authored the lock: the version it reports and the revision
/// it was built from. Compose evaluates from this revision, so the Rust that
/// authored a lock and the Nix that reads it are one tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Belmont {
    pub version: String,
    pub rev: Rev,
}

/// The locked nixpkgs. The one nixpkgs there is, so only the resolution is
/// written down: the spec renders the `fetchTree` node around it, and
/// `fetchTree` verifies the hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nixpkgs {
    pub rev: Rev,
    pub hash: String,
}

/// The pins a verb resolves outside the working tree and hands to authoring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pins {
    pub belmont: Belmont,
    pub nixpkgs: Nixpkgs,
}

/// The cluster's card: the endpoint id an operator dials, an intake file seals
/// to, and every host's card sits beside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub cluster: EndpointId,
}

/// Everything [`crate::Lock::build`] cannot derive from the tree: the pins,
/// the identity cards, and the rewrap's hashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolutions {
    pub belmont: Belmont,
    pub nixpkgs: Nixpkgs,
    pub identity: Identity,
    /// Each host's card, by name.
    pub hosts: BTreeMap<Name, EndpointId>,
    /// Each sealed file's blobs, by source path then by host. Sealing is a
    /// seed moment and verification holds no seed, so the addresses are
    /// carried rather than re-derived: authoring supplies what it sealed,
    /// verification lifts what the committed lock records, and a source the
    /// tree does not place is dropped by the build.
    pub sealed: BTreeMap<String, BTreeMap<Name, Hash>>,
}

impl Resolutions {
    /// Mint the cluster's cards from its seed and carry `sealed` from the
    /// rewrap. The seed decides every identity in the cluster, so this is the
    /// whole of what a lock needs a seed for.
    pub fn derive(
        seed: &Seed<identity::Cluster>,
        cluster: &Cluster,
        pins: Pins,
        sealed: BTreeMap<String, BTreeMap<Name, Hash>>,
    ) -> Result<Self> {
        let manifest = cluster.manifest()?;
        Ok(Resolutions {
            belmont: pins.belmont,
            nixpkgs: pins.nixpkgs,
            identity: Identity {
                cluster: seed.endpoint_id(),
            },
            hosts: manifest
                .nixos
                .hosts
                .keys()
                .map(|host| (host.clone(), seed.child(host).endpoint_id()))
                .collect(),
            sealed,
        })
    }
}
