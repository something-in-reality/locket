//! build: a locket in the store becomes each host's system, and a system becomes a disk.
//!
//! The chain runs [`declaration::Locket`] → [`Flake`] → [`nix::Derivation`] → [`nix::System`]
//! or [`Image`], each value made only by the step before it. A host's system is a [`nix::System`]
//! for either class, NixOS or darwin. [`Flake::new`] derives the locket's `flake.nix` from the
//! inputs `[locket]` and the modules its hosts import state, with the running locket's own source
//! as the input `locket`, has nix lock it into `flake.lock`, kept beside the locket's file, and
//! adds the locket's tree and the flake to the store, each a [`nix::Tree`]. [`update`] locks again the inputs an [`Update`] names and returns each input that
//! [`Moved`].
//!
//! nix reads the declaration tree, the locket's flake, and each host's configuration, which Rust
//! resolves and writes as TOML beside the flake in a tree of the store. The flake's outputs apply
//! its locket's `lib.compose` to each configuration, the declaration tree and the flake's
//! locked inputs, nix answers an evaluation it has made before from its evaluation cache, and a
//! NixOS host's module writes the configuration's `process` table into the closure for the host's
//! process. [`Flake`]'s [`Evaluate::system`] evaluates a host's system, whose toplevel's store
//! path identifies it before it is built, which a test evaluates in its own way; [`Flake::image`] evaluates a NixOS host's disk image, [`Flake::base_image`]
//! the image of the system that composes no host, and [`Flake::boot_image`] the one a new machine
//! for a host boots, which [`boots_own_image`] decides. [`Flake::new`] reads each host's state
//! version from the locket's file, refusing a host that states none with the newest the locked
//! flake offers, and every configuration carries its host's. Each system's toplevel links what it was composed from,
//! which [`SystemConfiguration`] reads and compares. [`builder`] is the builder of a NixOS host's
//! system. [`disk`] is where a guest's disk sits on its hypervisor. Building an image reads where
//! its ESP sits, and [`Image::stamp`] copies it with a host's credential; [`volume`] writes the
//! volume that carries a credential to a disk holding none, as a cloud host's second disk.
//!
//! `locket deploy` and `locket build image` evaluate through one [`Flake`], so a system's derivation
//! is the same whichever of them evaluates it. How each kind of machine comes to exist is the
//! `locket` binary's `create` module.
//!
//! # Images
//!
//! | Image | Carries | Booted by |
//! |---|---|---|
//! | Base ([`Flake::base_image`]) | No host: the same for every host of its platform and state version | A new NixOS host the locket can then deliver a system to: another host holds the log, and a builder other than the host builds its system |
//! | Own ([`Flake::image`]) | The host's whole system | The bootstrap alone: the host that holds the log, and a host no builder but itself builds ([`boots_own_image`]) |
//!
//! A host on the base image boots, reaches the log, is admitted once a `Declaration` names it,
//! installs its system and switches, as from any system to the next.
//!
//! An image carries no credential until it is given one. [`Image::stamp`] writes it into the ESP
//! of a guest's or a machine of its own's disk. Otherwise the system takes it at boot, when
//! `/boot/locket` is absent, from the file `locket` of a FAT volume labelled `locket` ([`volume`]),
//! writes it to `/boot/locket` and removes it from the volume: a USB stick serves a machine of its
//! own, and a second disk a cloud host.
//!
//! # Guests
//!
//! A Mac's system writes each guest's file for the hypervisor (`nix/modules/darwin/guests.nix`;
//! the keys are in the hypervisor's CLAUDE.md "Interface") from the guest's `system` table
//! (`memory`, `disk`, `shares`, `nested-virtualization`) and from the guest's own system's devices
//! (`nix/modules/devices.nix`): `locket.displays`, the windows of its desktop, a `u32` as the
//! hypervisor reads it, and `locket.sound`. A host that is not a guest is refused them.
//!
//! `lib.compose` takes the locket's systems by name: a darwin host reads each guest's devices of
//! them, and a guest's system reads nothing of its hypervisor's. The hypervisor powers a guest with
//! a display off at stop instead of saving it. [`SystemConfiguration`] names a change of a guest's
//! memory, disk, displays or sound for `diff`, and that power-off where a guest gains a display.
//!
//! # Examples
//!
//! `locket build image <host>`: a new machine's image, stamped with its credential.
//!
//! ```no_run
//! use build::Flake;
//! use identity::{Name, Root, Seed};
//!
//! # async fn first(
//! #     flake: &Flake<'_>,
//! #     root: &Seed<Root>,
//! #     name: &Name,
//! #     daemon: &mut nix::Daemon,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! let host = flake.declaration().host(name)?;
//! let image = flake
//!     .boot_image(host)
//!     .await?
//!     .build(daemon, std::path::Path::new("result"), |_| {})
//!     .await?;
//! let credential = flake.declaration().credential(root, host)?;
//! let path = format!("{name}.raw");
//! tokio::task::spawn_blocking(move || image.stamp(&credential, path)).await??;
//! # Ok(())
//! # }
//! ```

mod builder;
mod configuration;
mod error;
mod flake;
mod image;
mod inputs;
mod system_configuration;

pub use builder::{boots_own_image, builder};
pub use configuration::{GUESTS, disk, process};
pub use error::{Error, Result};
pub use flake::{Evaluate, Flake, Requirements, SecretRequirements};
pub use image::{Image, volume};
pub use inputs::{FLAKE, FLAKE_LOCK, InputName, Moved, Update, update};
pub use system_configuration::SystemConfiguration;
