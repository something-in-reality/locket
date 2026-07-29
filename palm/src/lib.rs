//! palm — the operator's tool over a cluster-data repo: parse the
//! declaration, author the lock, and act on the cluster it describes.
//!
//! # The verbs
//!
//! Five verbs and three utilities. Each takes a cluster directory
//! (`<repo>/clusters/<name>`) and `--seed`, with one deliberate exception —
//! `check` is seedless, so CI validates a change without ever holding the
//! root of trust. No verb is a superset of another.
//!
//! **`check`** — seedless. The declaration parses, every name it selects
//! exists in its root, and the committed lock is the one this declaration
//! re-authors: the projection is recomputed and compared, the tree pin is
//! re-derived from the working tree, and the nixpkgs pin is held to the
//! declared branch. `check` and `apply` run the same validation — two entry
//! points to one implementation is not drift.
//!
//! **`build <cluster>/<host> [--with-closure]`** — a local stamped image,
//! against the committed lock (it runs `check`'s validation first):
//! assemble the host's disk from the UKI, its credential, and the declared
//! layout; `--with-closure` additionally builds the host's closure into the
//! pool, so a genesis machine converges with no log to read from. Topology
//! is derived from the seed and rendered into the closure — the same
//! rendering `release` publishes, from the same source. Always local, never
//! dispatched. The artifact carries `host_root`, so `--out` is where it
//! lands, and palm refuses to write one into a git worktree unless `--out`
//! names the destination explicitly.
//!
//! **`apply`** — the cluster's one ceremony, in this order:
//!
//! 1. refuse off main, and refuse a dirty tree — an apply that cannot push
//!    is one that must not converge;
//! 2. author the lock (resolutions only: the nixpkgs pin, the tree pin, and
//!    each cloud host's image, resolved off the disk `palm build` wrote and
//!    otherwise carried forward from what was committed);
//! 3. validate that every secret's recipients match its placement, refusing
//!    the lock and naming the `palm secret` to run;
//! 4. commit exactly what was authored;
//! 5. converge the cloud — store the images the lock names, render the plane
//!    and the instances from the lock, and collect what the lock stopped
//!    naming;
//! 6. push: remote main is truth.
//!
//! The commit precedes the cloud leg deliberately, and that is what breaks
//! the first-apply circle for a cloud host: `apply` never builds, `build`
//! validates against the committed lock, so the lock must be truth on disk
//! before any image can exist. The first apply of a new cloud host therefore
//! commits its lock and then refuses the cloud leg, naming the `palm build`
//! to run; the apply after it converges. The lock is what the plan is
//! rendered from, so a machine is replaced when the lock changed and at no
//! other moment.
//!
//! **`release`** — publish `Build { revision, topology }` to the log, over
//! the mesh: an ephemeral seed-derived endpoint dials the log host's derived
//! endpoint id and authenticates with a seed-derived credential. The
//! revision is remote main's; a lock the pushed manifest would not re-author
//! refuses. From the fact on, the cluster builds and deploys itself.
//!
//! **`status`** — readiness: fold the status topic over the same mesh dial
//! and report the latest fact per host against the lock's host set.
//!
//! **`secret`** — seal a `.secret` (or reseal it in place) to its current
//! recipient set: every host its placement lands it on, and the seed.
//! Sealing is the one way recipients change; `apply` only ever validates.
//!
//! **`new`** — scaffold an app repo from the template. Thin; refined at the
//! app stage.
//!
//! **`rotate`** — move custody to a new seed: reseal every secret, re-author
//! every lock. Thin; the identity consequences are designed later.
//!
//! **`update`** — refresh the cluster's nixpkgs pin to the newest revision
//! of its declared branch and re-author the lock.
//!
//! # The shape
//!
//! The pure core is `manifest` (what a human writes) → `resolve` (the one
//! reader that walks the three roots) → [`protocol::lock`] (what Nix reads).
//! Everything else is the impure edge: the seal, git, the cloud, the mesh —
//! and the store edge, which is the `builder` crate's: one implementation
//! of tree staging, fetching and building, invoked here locally and by the
//! daemon as a duty. Modules are declared in dependency order: each uses
//! only those above it.

pub mod manifest;
pub mod seed;
pub mod tree;

pub mod check;
pub mod resolve;

pub mod secrets;

pub mod cloud;
pub mod dial;
pub mod repo;

pub mod apply;
pub mod build;
pub mod release;
pub mod status;

pub use manifest::Manifest;
pub use seed::Seed;
