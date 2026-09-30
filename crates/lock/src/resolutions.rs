//! The resolutions: everything a build cannot derive from the tree. Authoring
//! mints the identity cards from the cluster seed and resolves the pins;
//! verification lifts both from the committed lock, so a build without a seed
//! re-authors byte for byte.

use std::collections::BTreeMap;

use identity::{EndpointId, Name, Seed};
use serde::{Deserialize, Serialize};

use crate::Cluster;
use crate::error::Result;
use protocol::{Hash, Rev};

/// The belmont that authored the lock: the version it reports and the revision
/// it was built from.
///
/// Compose evaluates from this revision, so the Rust that authored a lock and
/// the Nix that reads it are one tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Belmont {
    /// The crate version the authoring belmont reports.
    pub version: String,
    /// The revision the authoring belmont was built from.
    pub rev: Rev,
}

/// The locked nixpkgs.
///
/// The one nixpkgs there is, so only the resolution is written down: the spec
/// renders the `fetchTree` node around it, and `fetchTree` verifies the hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nixpkgs {
    /// The nixpkgs revision the branch resolved to.
    pub rev: Rev,
    /// The NAR hash `fetchTree` holds the fetched tree to.
    pub hash: String,
}

/// The pins a verb resolves outside the working tree and hands to authoring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pins {
    /// The belmont that authors the lock.
    pub belmont: Belmont,
    /// The nixpkgs the cluster's hosts build from.
    pub nixpkgs: Nixpkgs,
}

/// The cluster's card: the endpoint id an operator dials, an intake file seals
/// to, and every host's card sits beside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    /// The cluster's endpoint id, minted from the cluster seed.
    pub cluster: EndpointId,
}

/// Everything [`crate::Lock::build`] cannot derive from the tree: the pins,
/// the identity cards, and the rewrap's hashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolutions {
    /// The belmont that authors the lock.
    pub belmont: Belmont,
    /// The nixpkgs the cluster's hosts build from.
    pub nixpkgs: Nixpkgs,
    /// The cluster's card.
    pub identity: Identity,
    /// Each host's card, by name.
    pub hosts: BTreeMap<Name, EndpointId>,
    /// Each sealed file's blobs, by source path then by host.
    ///
    /// Sealing is a seed moment and verification holds no seed, so the
    /// addresses are carried rather than re-derived: authoring supplies what it
    /// sealed, verification lifts what the committed lock records, and a source
    /// the tree does not place is dropped by the build.
    pub sealed: BTreeMap<String, BTreeMap<Name, Hash>>,
}

impl Resolutions {
    /// Mints the cluster's cards from its seed and carries `sealed` from the
    /// rewrap.
    ///
    /// The seed decides every identity in the cluster, so this is the whole of
    /// what a lock needs a seed for.
    ///
    /// # Errors
    ///
    /// Whatever reading the cluster's declaration refuses with.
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
