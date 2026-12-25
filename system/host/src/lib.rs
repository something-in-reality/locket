//! What `builder`, `nixos` and `nix-darwin` share: the host's store through nix, the files of its
//! secrets directory, and the parts of a switch that are the same on every platform.

pub mod backup;
mod error;
mod fetch;
pub mod files;
pub mod log;
mod resources;
pub mod store;
pub mod trial;

pub use error::{Error, Result};
pub use fetch::{Need, builder, fetch, realise};
pub use resources::{CURRENT, State, Step, Wanted, files, find, make, switch};
