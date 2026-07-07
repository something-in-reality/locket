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
//!        ▼  nix/interpreter/compose.nix — the one interpreter
//! nixosConfigurations                      (closures)
//! ```

// authoring: manifest in, lock out
pub mod lock;
pub mod manifest;
pub mod resolve;

// custody: the seed, its keys, its secrets
pub mod identity;
pub mod rotate;
pub mod secret;

// shipping: remote main is truth
pub mod push;
pub mod remote;

// converging: build, deliver, switch
pub mod activate;
pub mod cache;
pub mod cloud;
pub mod deploy;
pub mod nix;
pub mod protocol;

// the mesh: dial, enroll, bridge
pub mod enroll;
pub mod mesh;
pub mod ssh;

mod proc;

pub use lock::{File, Host, Lock, NarHash, Pin, StorePath, User};
pub use manifest::{FeaturePath, HostName, Manifest, Subpath, System};
