//! palm-core — the pure core of palm.
//!
//! Everything here is effect-free logic: the world model, the repo reader,
//! identity derivation. The same crate builds twice: as an rlib linked by
//! the native CLI, and as a wasm component (the `palm:host` control world)
//! that hostd runs. Effects live with whichever shell is hosting the core.

pub mod cloud;
pub mod identity;
pub mod model;
pub mod worldgen;

#[cfg(target_arch = "wasm32")]
mod component;
