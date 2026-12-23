//! Code shared by the controllers of builds and systems, `builder`, `nixos` and `nix-darwin`.
//!
//! - [`store`]: access to the host's store through nix: the paths it lacks, copying them from
//!   another store, signing them, and the links that act as GC roots for the paths a controller
//!   keeps.
//! - [`fetch`](fetch()): putting a build in a host's store, from the builder's or by building it.
//! - [`mod@files`]: the files of the host's secrets directory, and [`buckets`]: those of its buckets.
//! - [`find`], [`files`](files()), [`apps`], [`make`] and [`systems`]: what `nixos` and `nix-darwin`
//!   make alike: the host's files and apps, and the links that say which system it runs, boots and
//!   tries.
//! - [`log`]: nix's command line, and reading its standard error under
//!   `--log-format internal-json` for the cause of a failure.

pub mod buckets;
mod error;
mod fetch;
pub mod files;
pub mod log;
pub mod store;
mod things;

use locket::schema::Name;

pub use error::{Error, Result};
pub use fetch::{Need, builder, fetch, realise};
pub use things::{
    CURRENT, PROFILE, State, Step, Unit, Wanted, apps, begin, end, files, find, give_up, make,
    set_profile, systems, unless_refused,
};

/// Returns the name of the thing that is the build of the app `app`, on the builder and on each host
/// that the app runs on.
#[must_use]
pub fn app(app: &Name) -> String {
    format!("{APP}{app}")
}

/// What the name of each app's build begins with.
const APP: &str = "app ";

/// Returns the name of the builder's thing that is the system of `host`.
#[must_use]
pub fn system(host: &Name) -> String {
    format!("system {host}")
}

/// Returns the name of the builder's thing that is the derivation of the system of `host`, which
/// builds it itself.
#[must_use]
pub fn derivation(host: &Name) -> String {
    format!("derivation {host}")
}
