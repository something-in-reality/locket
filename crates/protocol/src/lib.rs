//! The decisions of Locket, as synchronous functions from values to values.
//!
//! This crate has no dependencies, and neither reads nor changes anything outside of its arguments.
//! The daemon, the simulation and the proofs in `proofs` use the same functions. The feature `serde`
//! adds the encoding of keys, positions and the files of the log.

pub mod app;
mod key;
pub mod log;
pub mod switch;

pub use key::{Key, Position};
