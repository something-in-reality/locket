//! palm — the deploy pipeline, one direction: manifest → resolve → lock →
//! deploy.
//!
//! The types (`Manifest` — what a human writes — and `Lock` — what Nix
//! consumes) plus `resolve`, the one reader that walks the data repo and
//! resolves the cluster into the lock, form the pure core. `deploy` is the
//! impure edge: nix, tofu, secret sealing, identity minting, and the per-host
//! drive.
//!
//! Flow, one direction only:
//!
//! ```text
//! clusters/<c>/cluster.toml + features/            (human-written declarations)
//!        │
//!        ▼  `palm` — the one reader: walk, validate, derive, enumerate
//! clusters/<c>/lock                        (generated, committed, never hand-edited)
//!        │
//!        ▼  palm/nix/compose.nix — the one interpreter
//! nixosConfigurations                      (closures)
//! ```
//!
//! The lock is *facts + a pin*: identity, the feature projection, placements,
//! and a content-addressed pin to the feature tree. Config stays as real
//! `.nix` in that tree; the lock points at it by subpath, never inlines it.

pub mod cloud;
pub mod deploy;
pub mod identity;
pub mod lock;
pub mod manifest;
pub mod resolve;
pub mod secret;

mod effects;
mod machine;

pub use lock::{File, Host, Lock, NarHash, Pin, StorePath, User};
pub use manifest::{FeaturePath, HostName, Manifest, Platform, Subpath, System};
