//! Git, inside lock: the repository an operator commits from and a builder fetches into, the
//! commit's assembly and signature, and fetch and push over SSH.

mod commit;
mod fetch;
mod push;
mod repository;
mod ssh;

pub use repository::{Repository, Revision};
