//! [`Document`]: everything nix reads of one host, resolved by Rust.

use identity::Name;
use lock::role::Topology;
use lock::{Composition, Declaration, Nixpkgs};
use nix::{FlakeRef, System};
use serde::Serialize;

use crate::error::Result;

/// One host's document, as `lib.compose` reads it: the host's name, its system, the nixpkgs pin,
/// its composition, and the cluster's topology.
///
/// Every value is resolved, and `lib.compose` sets each as its NixOS option. The generic system's
/// document names no host, and its composition and topology are empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Document {
    host: Option<Name>,
    system: System,
    nixpkgs: FlakeRef,
    #[serde(flatten)]
    composition: Composition,
    topology: Topology,
}

impl Document {
    /// Returns the document of `host`, as `declaration` resolves it.
    ///
    /// # Errors
    ///
    /// [`Error::Lock`](crate::Error::Lock) when the cluster declares no such host.
    pub fn new(declaration: &Declaration, host: &Name) -> Result<Self> {
        let resolved = declaration.host(host)?;
        Ok(Document {
            host: Some(host.clone()),
            system: resolved.system(),
            nixpkgs: FlakeRef::from(declaration.nixpkgs()),
            composition: resolved.composition().clone(),
            topology: declaration.topology(),
        })
    }

    /// Returns the generic system's document: no host, on `system`, from `nixpkgs`.
    #[must_use]
    pub fn generic(system: System, nixpkgs: &Nixpkgs) -> Self {
        Document {
            host: None,
            system,
            nixpkgs: FlakeRef::from(nixpkgs),
            composition: Composition::default(),
            topology: Topology::default(),
        }
    }
}
