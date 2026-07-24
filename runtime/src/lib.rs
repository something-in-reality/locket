//! The data-plane host: apps are functions `handle: event → effects`; this crate owns
//! everything else — the loop, the offsets, the grants, the capability hosts. The member
//! daemon seats it on the log; `012-replay` seats the same host on a fixture tape.

pub mod consume;
pub mod harness;
pub mod host;
pub mod manifest;
