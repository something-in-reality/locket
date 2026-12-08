//! nix's binary cache over HTTP, served from memory, and the narinfo as nix writes it.
//!
//! [`Cache`] serves the surface `nix-cache` serves: `nix-cache-info`, a narinfo by its store
//! path's hash, and a NAR by its file name. It records every request nix makes of it.
//! [`Narinfo`] reads from a narinfo the three things `nix-cache` keys and sizes by.

mod cache;
mod narinfo;

pub use cache::{CACHE_INFO, Cache, Request};
pub use narinfo::{Error, Narinfo};
