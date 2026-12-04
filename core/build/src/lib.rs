//! The evaluation of a locket: each host's system, what each system states to the rest of the
//! locket, and its disk image.
//!
//! [`Flake::new`] derives the locket's `flake.nix` from the inputs `[locket]` and the parts state,
//! with this locket [`source`] as the input `locket`, has nix lock it beside the locket's file,
//! and adds the declaration tree and the flake to the store. Its outputs apply `lib.compose` to
//! each host's configuration, with every module of locket's `modules/`. [`update`] locks again the
//! inputs an [`Update`] names.
//!
//! [`Evaluate`], which [`Flake`] implements, evaluates a host's system to its
//! [`nix::Derivation`], its `configuration.json` to a [`System`], and its [`Image`]: its own, or
//! the base image of its platform ([`boots_own_image`] decides which a new host boots).
//! [`required`] gathers what the locket and each host require of the world as
//! [`provider::Required`].
//!
//! The options a module states and the refusals of evaluation are `CLAUDE.md`'s "What a module
//! states"; `nix/` holds `lib.compose` and the core's NixOS and darwin modules.

mod configuration;
mod error;
mod flake;
mod image;
mod inputs;
mod system;

pub use error::{Error, Result};
pub use flake::{Evaluate, Flake, required};
pub use image::{Image, boots_own_image};
pub use inputs::{FLAKE, FLAKE_LOCK, InputName, Moved, Update, source, update};
pub use system::{Mount, Persistence, SecretKind, System, Unit};
