//! palm — the deploy pipeline, one direction: manifest → resolve → lock →
//! deploy.
//!
//! The types (`Manifest` — what a human writes — and `Lock` — what Nix
//! consumes) plus `resolve`, the one reader that walks the data repo and
//! resolves the cluster into the lock, form the pure core. `deploy` is the
//! impure edge: nix, tofu, secret sealing, identity minting, and the per-host
//! drive. One library; `palm/cli` (the tool) and `palm/daemon` (palmd, the
//! pull daemon) are its thin binaries.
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

pub mod activate;
pub mod cache;
pub mod cloud;
pub mod deploy;
pub mod enroll;
pub mod identity;
pub mod lock;
pub mod manifest;
pub mod mesh;
pub mod nix;
mod proc;
pub mod protocol;
pub mod push;
pub mod resolve;
pub mod rev;
pub mod rotate;
pub mod secret;
pub mod ssh;

pub use lock::{File, Host, Lock, NarHash, Pin, StorePath, User};
pub use manifest::{FeaturePath, HostName, Manifest, Subpath, System};
