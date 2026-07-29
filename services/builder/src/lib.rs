//! The builder service — one implementation, two invocations. As a daemon
//! duty it folds BUILD facts and produces the CLOSURE and DEPLOY facts the
//! cluster converges on; as `palm build` the same functions run locally
//! against the operator's working tree. Neither is a wrapper around the
//! other: this crate is the one way a closure gets built, and palm depends
//! on it.

pub mod duty;
pub mod proc;
pub mod repo;
pub mod sign;
pub mod store;
pub mod verify;

pub use duty::{Built, Deps, Machinery, Produce, Wait, follow};
