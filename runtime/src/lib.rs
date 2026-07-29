//! The data-plane host: apps are functions `handle: event → effects`; this crate owns
//! everything else — the loop, the offsets, the grants, the capability hosts. `belmont-replay`
//! is its one caller; member links it for `host::database::ALPN` and nothing more.

pub mod consume;
pub mod harness;
pub mod host;
pub mod manifest;
