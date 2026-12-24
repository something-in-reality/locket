//! What `builder`, `nixos` and `nix-darwin` share: the host's store through nix, the files of its
//! secrets directory, and the parts of a switch that are the same on every platform.

pub mod backup;
mod error;
mod fetch;
pub mod files;
pub mod log;
pub mod storage;
pub mod store;
mod things;

use locket::schema::Name;

pub use error::{Error, Result};
pub use fetch::{Need, builder, fetch, realise};
pub use things::{
    CURRENT, PROFILE, State, Step, Unit, Wanted, apps, begin, end, files, find, give_up, make,
    set_profile, systems, unless_refused,
};

/// Returns the name of the thing that is the build of `app`, on the builder and on each host of it.
#[must_use]
pub fn app(app: &Name) -> String {
    format!("{APP}{app}")
}

const APP: &str = "app ";

/// Returns the name of the builder's thing that is the system of `host`.
#[must_use]
pub fn system(host: &Name) -> String {
    format!("system {host}")
}

/// Returns the name of the builder's thing that is the derivation of the system of `host`, for a
/// host that builds it itself.
#[must_use]
pub fn derivation(host: &Name) -> String {
    format!("derivation {host}")
}
