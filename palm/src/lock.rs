//! lock: manifest in, lock out — the pure core and its one reader.
//!
//! The lock itself is `clusters/<c>/cluster.lock` — facts + a pin; Nix reads
//! it, then the pinned tree. `manifest` is what a human writes, `resolve`
//! projects it into the lock.

pub mod manifest;
pub mod resolve;

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::lock::manifest::{
    AppName, BuilderDecl, FeaturePath, HostName, ObjectDecl, Placement, ServiceDecl, Subpath,
    System, name_type,
};
use crate::seed::identity::EndpointId;

name_type!(
    /// A `/nix/store/…` path, as `nix store add` prints it.
    StorePath,
    |s: &str| s.starts_with("/nix/store/"),
    "a /nix/store/… path"
);

name_type!(
    /// An SRI NAR hash, as `nix hash path` prints it (`sha256-…`).
    NarHash,
    |s: &str| s.starts_with("sha256-") || s.starts_with("sha256:"),
    "an SRI hash, e.g. sha256-…"
);

/// A content-addressed pin to the feature tree: the recursive NAR hash,
/// shaped as the integrity half of a flake.lock `path` node
/// (`{ type = "path"; narHash; }`). The committed lock holds *only* the hash,
/// never a `/nix/store` path — a store path is machine-local and
/// garbage-collectable, so a lock naming one could not be rebuilt after a GC.
/// At build time palm re-materialises the tree from source and injects its
/// store path, completing the node `builtins.fetchTree` consumes and verifies
/// against this hash.
///
/// Write-only: rendered for `fetchTree`, never read back — hence private
/// behind `Pin::of`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    #[serde(rename = "type")]
    kind: PinKind,
    #[serde(rename = "narHash")]
    nar_hash: NarHash,
}

/// The flake.lock node type. Only `path` exists today; the field pins the
/// `"type": "path"` discriminator `fetchTree` dispatches on.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PinKind {
    Path,
}

impl Pin {
    /// Construct the pin from the tree's recursive NAR hash (`nix hash path`).
    pub fn of(nar_hash: NarHash) -> Self {
        Pin {
            kind: PinKind::Path,
            nar_hash,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Lock {
    pub cluster: String,
    /// `[cluster.services] log`, verbatim; compose injects the broker on its
    /// hosts and points every tunnel there. Absent: no broker, no tunnels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<ServiceDecl>,
    /// The operator's log principal: the broker username `palm status`
    /// authenticates as — the read-only reader the push ceremony provisions.
    /// A PUBLIC fact; the password is a seed-derived leaf, never here. Present
    /// iff the cluster runs a log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_log: Option<String>,
    /// `[cluster.app-services] database`, verbatim; compose enables postgres
    /// on its hosts and every member reaches it over the mesh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<ServiceDecl>,
    /// `[cluster.services] builder`, verbatim — the hosts that turn locks
    /// into signed closures and the knobs their builds run under. Absent: no
    /// builder, the degenerate direct converge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builder: Option<BuilderDecl>,
    /// `[cluster.services] object`, verbatim — the durable holders and the
    /// grace window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<ObjectDecl>,
    /// The closure signing public key (`<cluster>:…`) every member trusts;
    /// present iff a builder is declared. A derived fact — the seed holds the
    /// pen, the lock distributes the trust.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key: Option<String>,
    /// The delivery verifying key, hex — hosts check pushed secret bundles
    /// against it. A derived fact, like the signing key: the lock distributes
    /// the trust, the seed holds the pen. Absent only in pre-derivation locks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_key: Option<String>,
    /// Where the mesh homes: `"default"` (n0's public relays) or the owned
    /// relay's url. None: direct paths and mDNS only.
    pub relay: Option<String>,
    /// Content-addressed pin to the feature tree. `None` only in the
    /// pre-author draft `resolve` produces; a committed lock always carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Pin>,
    /// Apps placed onto hosts, keyed by app name. Empty: no apps.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub apps: BTreeMap<AppName, App>,
    pub hosts: BTreeMap<HostName, Host>,
}

/// An app as the lock carries it: its flake ref and the hosts it lands on.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    pub source: String,
    pub hosts: Vec<HostName>,
}

/// A file placed onto a host: repo-relative `src` lands at the absolute `dst`,
/// owned by `owner:group`, with `dirs` (its ancestor directories, absolute)
/// created and owned the same. palm resolves destination and ownership from
/// the tree — a `home/` file under the user's home, a `root/` file at the
/// absolute path from `/` — so the interpreter places what it is handed and
/// decides nothing.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub src: String,
    pub dst: String,
    pub owner: String,
    pub group: String,
    /// Ancestor directories to create (absolute), owned like the file.
    /// Always present — empty when the destination sits at the tree root.
    #[serde(default)]
    pub dirs: Vec<String>,
}

/// A user on a host, declared by a `users/<name>` feature whose
/// `default.nix` carries `user = {…}`.
#[derive(Debug, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    /// Tree-relative subpath to the user's `default.nix` in the pinned feature
    /// tree (e.g. `features/users/dyl/default.nix`). compose imports the real
    /// file by subpath.
    pub module: Subpath,
    /// The account's uid, derived purely from the name — the same on every
    /// host and cluster, known before first boot, so enrollment can chown a
    /// home that doesn't exist yet. Absent only in pre-derivation locks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
}

/// One thing that survives a reboot on a pool host. Declared directories and
/// every delivered secret's destination — delivered state must outlive tmpfs.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Persist {
    pub path: String,
    pub kind: PersistKind,
    pub user: String,
    pub group: String,
    pub mode: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PersistKind {
    Dir,
    File,
}

/// A host as the lock states it. Unknown keys are refused.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The nix double, derived from the host's declared architecture.
    pub system: System,
    /// How the host comes into existence; compose derives the machine
    /// description from it.
    pub placement: Placement,
    /// What survives a reboot, beyond the machine story's base set. Read only
    /// on a metal member: the pool composes `environment.persistence` from it,
    /// and a cloud member's hardware module composes none — its stateful disk
    /// persists everything, so these entries have no reader there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub persist: Vec<Persist>,
    /// The complete feature list: the `[nixos]` features followed by this
    /// host's declared features. The interpreter receives it verbatim.
    pub features: Vec<FeaturePath>,
    /// Users declared by this host's `users/<name>` features.
    pub users: Vec<User>,
    pub settings: serde_json::Map<String, serde_json::Value>,
    /// The host's endpoint id: the public half of its iroh key, derived from
    /// the seed at resolve. Always present — identity is a derived fact.
    pub endpoint: EndpointId,
    /// Every config module, in merge order (features in declared order), as a
    /// tree-relative subpath into the pinned feature tree (e.g.
    /// `features/security/default.nix`). compose imports the real `.nix`.
    pub modules: Vec<Subpath>,
    /// Files placed onto the host from the store: a feature's `home/` tree for
    /// each human user (owned by that user), and its `root/` tree at the
    /// absolute path from `/` (owned by root). Owner is the tree, never
    /// declared. Secrets are not here — a `.secret` is delivered at push and
    /// enroll, never a committed artifact nor part of the lock.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<File>,
}

impl Lock {
    /// The log's broker host — validation holds the service to one host, so
    /// `first` is the whole list.
    pub fn log_host(&self) -> Option<&HostName> {
        self.log.as_ref().and_then(|s| s.hosts.first())
    }

    /// The database host, under the same one-host rule.
    pub fn database_host(&self) -> Option<&HostName> {
        self.database.as_ref().and_then(|s| s.hosts.first())
    }

    /// The builder host, under the same one-host rule.
    pub fn builder_host(&self) -> Option<&HostName> {
        self.builder.as_ref().and_then(|b| b.hosts.first())
    }

    /// nix `--max-jobs` for this cluster's builds; the builder's declared
    /// default when the lock names none.
    pub fn jobs(&self) -> u32 {
        self.builder
            .as_ref()
            .map_or_else(manifest::default_jobs, |b| b.jobs)
    }

    /// nix `--cores` for this cluster's builds; the builder's declared
    /// default when the lock names none.
    pub fn cores(&self) -> u32 {
        self.builder
            .as_ref()
            .map_or_else(manifest::default_cores, |b| b.cores)
    }

    /// Stable, diff-friendly rendering; the lock is committed and never hand
    /// edited.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self).context("serializing the lock")? + "\n")
    }
}
