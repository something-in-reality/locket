//! palm — the release pipeline, one direction: manifest → resolve → lock →
//! push.
//!
//! The types (`Manifest` — what a human writes — and `Lock` — what Nix
//! consumes) plus `resolve`, the one reader that walks the data repo and
//! resolves the cluster into the lock, form the pure core. `converge` and
//! `repo` are the impure edge: nix, tofu, secret sealing, identity minting,
//! and the push ceremony. One library; `palm/cli` (the tool) is its thin
//! binary, and the member daemon links it for the converge-plane semantics.
//!
//! Modules are declared in dependency order: each uses only those above it.

pub mod converge;
pub mod lock;
pub mod mesh;
pub mod proc;
pub mod repo;
pub mod seed;

pub use lock::manifest::{AppName, FeaturePath, HostName, Manifest, Subpath, System};
pub use lock::{File, Host, Lock, NarHash, Pin, StorePath, User};
pub use seed::identity::Seed;
