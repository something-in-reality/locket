//! The evaluation of a locket: each host's system, what each system states to the rest of the
//! locket, and the base image a new machine of its platform boots.
//!
//! [`Flake::new`] derives the locket's `flake.nix` from the inputs `[locket]` and the parts state,
//! with this locket [`source`] as the input `locket`, has nix lock it in a scratch directory from
//! the lock kept beside the locket's file, and adds the declaration tree and the flake to the
//! store. Its outputs apply `lib.compose` to each host's configuration, with every module of
//! locket's `modules/`. [`Flake::write_lock`] keeps its lock beside the locket's file, and
//! [`update`] locks again the inputs an [`Update`] names and keeps that lock.
//!
//! [`Evaluate`], which [`Flake`] implements, evaluates a host's system to its
//! [`nix::Derivation`], its `configuration.json` to a [`System`], and the base image of its
//! platform to the published file nix fetches into the store, the input `image-<platform>` of
//! locket's flake.
//! [`required`] gathers what each host requires of the world as [`provider::Required`].
//!
//! The options a module states and the refusals of evaluation are `CLAUDE.md`'s "What a module
//! states"; `nix/` holds `lib.compose` and the core's NixOS and darwin modules.

mod configuration;
mod error;
mod flake;
mod inputs;
mod system;

pub use error::{Error, Result};
pub use flake::{Evaluate, Flake, required};
pub use inputs::{FLAKE, FLAKE_LOCK, InputName, Moved, Update, source, update};
pub use system::{Mount, Persistence, SecretKind, System, Unit};
