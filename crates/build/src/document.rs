//! [`Document`]: everything nix reads of one host, resolved by Rust.

use std::collections::BTreeSet;

use identity::Name;
use lock::{Declaration, File, Nixpkgs, Roles, Topology};
use nix::{NarHash, System};
use serde::Serialize;

use crate::error::Result;

/// One host's composition, as `lib.compose` reads it: the host's name, its system, the nixpkgs pin,
/// the modules and packages its selections name, its users, the files it places, the roles it
/// holds, and the cluster's topology.
///
/// Every value is resolved: `lib.compose` routes each field onto NixOS and derives nothing. The
/// generic system's document names no host, and holds the system and the pin alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Document {
    host: Option<Name>,
    system: System,
    nixpkgs: Fetch,
    modules: Vec<String>,
    packages: BTreeSet<String>,
    users: Vec<String>,
    files: Vec<File>,
    roles: Roles,
    topology: Topology,
}

/// The `fetchTree` node of the nixpkgs pin, which holds the fetch to its NAR hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Fetch {
    #[serde(rename = "type")]
    kind: &'static str,
    owner: &'static str,
    repo: &'static str,
    rev: String,
    #[serde(rename = "narHash")]
    nar_hash: NarHash,
}

impl From<&Nixpkgs> for Fetch {
    /// Returns the pin as the `github` fetcher's node.
    fn from(pin: &Nixpkgs) -> Self {
        Fetch {
            kind: "github",
            owner: "NixOS",
            repo: "nixpkgs",
            rev: pin.revision.to_string(),
            nar_hash: pin.hash,
        }
    }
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
            nixpkgs: Fetch::from(declaration.nixpkgs()),
            modules: resolved.modules().to_vec(),
            packages: resolved.packages().clone(),
            users: resolved.users().map(str::to_owned).collect(),
            files: resolved.files().to_vec(),
            roles: resolved.roles().clone(),
            topology: declaration.topology(),
        })
    }

    /// Returns the generic system's document: no host, on `system`, from `nixpkgs`.
    #[must_use]
    pub fn generic(system: System, nixpkgs: &Nixpkgs) -> Self {
        Document {
            host: None,
            system,
            nixpkgs: Fetch::from(nixpkgs),
            modules: Vec::new(),
            packages: BTreeSet::new(),
            users: Vec::new(),
            files: Vec::new(),
            roles: Roles::default(),
            topology: Topology::default(),
        }
    }
}
