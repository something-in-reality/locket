//! palm — the deploy pipeline, one direction: manifest → resolve → lock →
//! deploy.
//!
//! The types (`Manifest` — what a human writes — and `Lock` — what Nix
//! consumes) plus `resolve`, the one reader that walks the data repo and
//! resolves the cluster into the lock, form the pure core. `deploy` is the
//! impure edge: nix, tofu, secret sealing, identity minting, and the per-host
//! drive. One library; `palm/cli` (the tool) and `palm/daemon` (palm-daemon,
//! the pull daemon) are its thin binaries.
//!
//! Flow, one direction only:
//!
//! ```text
//! clusters/<c>/cluster.toml + features/            (human-written declarations)
//!        │
//!        ▼  `palm` — the one reader: walk, validate, derive, enumerate
//! clusters/<c>/cluster.lock                        (generated, committed, never hand-edited)
//!        │
//!        ▼  nix/compose.nix — the one interpreter
//! nixosConfigurations                      (closures)
//! ```
//!
//! Modules are grouped in dependency order: each group uses only groups above it.

// vocabulary — the terms everything else speaks
pub mod identity;
pub mod manifest;
pub mod mesh;
mod proc;
pub mod protocol;

// the artifact — what declarations become
pub mod lock;

// the reader
pub mod resolve;

// the edges — store, secrets, remote, cloud, machine, mesh doors
pub mod activate;
pub mod cache;
pub mod cloud;
pub mod enroll;
pub mod nix;
pub mod remote;
pub mod secret;
pub mod ssh;

// the drivers — the verbs
pub mod deploy;
pub mod push;
pub mod rotate;

pub use lock::{File, Host, Lock, NarHash, Pin, StorePath, User};
pub use manifest::{FeaturePath, HostName, Manifest, Subpath, System};
