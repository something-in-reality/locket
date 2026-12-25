//! What `builder` and `system` share: a host's nix store, and what nix writes.

mod error;
pub mod log;
pub mod store;

pub use error::{Error, Result, failed};
