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

// lock: manifest in, lock out — the pure core and its one reader.
pub mod lock;

// seed: the seed, its keys, its secrets.
pub mod seed;

// repo: remote main is truth.
pub mod repo;

// converge: build, deliver, switch.
pub mod converge;

// mesh: dial, bridge, and the birth medium.
pub mod mesh;

pub mod proc;

pub use lock::manifest::{AppName, FeaturePath, HostName, Manifest, Subpath, System};
pub use lock::{File, Host, Lock, NarHash, Pin, StorePath, User};
pub use seed::identity::Seed;
