//! The builder service — one implementation, two invocations. As a daemon
//! duty it folds BUILD facts and produces the CLOSURE and DEPLOY facts the
//! cluster converges on; as `palm build` the same functions run locally
//! against the operator's working tree. Neither is a wrapper around the
//! other: this crate is the one way a closure gets built, and palm depends
//! on it.
//!
//! Parked for the builder redesign (054 §4.7): dispatch and scheduling
//! policy, and multi-builder — which is only more consumers of this same
//! log, a shared worker pool, so nothing here assumes it and nothing here
//! precludes it (the fold reads by absolute cursor, never a consumer
//! group). The seedless-check-alternatives review (dyl/026 §4.2) is parked
//! with `verify`; trust beyond the derived signing key is parked with
//! `sign`.

pub mod duty;
pub mod proc;
pub mod repo;
pub mod sign;
pub mod store;
pub mod verify;

pub use duty::{Built, Deps, Machinery, Produce, Wait, follow};
