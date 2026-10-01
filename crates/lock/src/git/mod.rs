//! Git, inside lock: the repository an operator commits from and a builder fetches into, the
//! commit's assembly and signature, fetch and push over SSH, and a commit's tree exported to a
//! directory.

mod commit;
mod export;
mod fetch;
mod push;
mod repository;
mod ssh;

pub use repository::{Repository, Revision};
