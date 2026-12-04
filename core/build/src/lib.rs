//! build: a locket becomes each host's system, what each system states to the rest of the
//! locket, and a system a disk.
//!
//! The chain runs [`declaration::Locket`] → [`Flake`] → [`nix::Derivation`] → [`nix::System`]
//! or [`Image`]. [`Flake::new`] derives the locket's `flake.nix` from the inputs `[locket]` and
//! the parts its hosts take state, with a locket [`source`] as the input `locket`, has nix lock
//! it into `flake.lock`, kept beside the locket's file, and adds the locket's directory and the
//! flake to the store. [`update`] locks again the inputs an [`Update`] names and returns each
//! input that [`Moved`].
//!
//! nix reads the declaration tree, the locket's flake and each host's configuration, which Rust
//! writes as TOML beside the flake. The flake's outputs apply locket's `lib.compose` to each
//! configuration, with every module of locket's `modules/`: each `modules/<module>/nix/module.nix`
//! is imported into every NixOS host, inert until its own options are set, and handed `systems`,
//! every host's system by name. With `modules/` absent the core composes alone.
//!
//! # What a system states
//!
//! Each system's toplevel links `configuration.json`, which [`System`] reads: its units, each a
//! systemd service with its [`control::Grant`], what it requires of the world
//! ([`provider::Requirements`]), and what it was composed from. A module states these as NixOS
//! options:
//!
//! | Option | States |
//! |---|---|
//! | `locket.units.<name> = { service; append; read; serves; }` | A unit: its service takes its `Credential<Unit>` as the systemd credential `locket`, the secret kind `credential` |
//! | `systemd.services.<service>.secrets.<name>` | A secret the service reads: `sealed`, `derived`, `ed25519`, `p256` or `credential` |
//! | `locket.persistence` | What a NixOS host keeps across boots of its tmpfs root |
//! | `locket.requires = { names; records; buckets; }` | What the host needs from outside the locket; its ports are `networking.firewall`'s |
//! | `locket.ingress = { http.<name>.unit; tcp; }` | What the host offers through the locket's edge |
//! | `locket.ingress.controller` | Set by the module that implements every host's ingress on its host |
//! | `locket.builder.enable`, `locket.builder.package` | The core's unit `builder`, the service `locket-builder` |
//!
//! Evaluation refuses, in locket's words, a unit name or prefix out of its grammar, two units of
//! one service, an ingress to a unit the host lacks, and an ingress while no host of the locket
//! sets `locket.ingress.controller`. [`required`] gathers the locket's own requirements, from the
//! `locket` module of `[locket] modules`' parts ([`Evaluate::requirements`]), and each host's, as
//! [`provider::Required`].
//!
//! # Images
//!
//! | Image | Carries | Booted by |
//! |---|---|---|
//! | Base ([`Evaluate::base_image`]) | No host: the same for every host of its platform and state version | A new NixOS host the locket can deliver a system to |
//! | Own ([`Evaluate::image`]) | The host's whole system | A host that must run before any other can build for it: the first store host, and a host no other builds for ([`boots_own_image`]) |
//!
//! An image carries no credential until [`provider::Image::stamp`] writes it into a copy's ESP,
//! at the bounds [`Image::esp`] reads when it is built; otherwise the system takes it at boot from
//! the file `locket` of a FAT volume labelled `locket` ([`provider::volume`]).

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
