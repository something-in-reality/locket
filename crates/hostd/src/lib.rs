//! hostd — the native layer of a 012 host, licensed to do exactly four
//! things: load the identity face, run the mesh endpoint, make components
//! callable, and wire their capabilities. Native code moves bytes to and
//! from components; it never interprets them.
//!
//! The host's control logic is palm-core compiled as a wasm component:
//! hostd routes each control request into `palm.wasm` and carries the
//! answer back onto the mesh.

pub mod config;
pub mod runtime;
