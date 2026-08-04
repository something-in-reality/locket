//! The builder service — one implementation, two invocations. As a daemon
//! task it folds BUILD facts and produces the CLOSURE and DEPLOY facts the
//! cluster converges on; as `palm build` the same functions run locally
//! against the operator's working tree. This crate is how a closure gets
//! built, and palm depends on it.

pub mod build;
pub mod proc;
pub mod repo;
pub mod sign;
pub mod store;
pub mod verify;

pub use build::{Build, BuildOutput, Deps, Nix, WaitConfig, follow};
