//! The crate's error: a topology that fails to parse.

use identity::Name;

/// The result of a `protocol` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `protocol` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A role or an app names a host the topology lacks.
    #[error("expected {holder} to name a host of the topology, found `{found}`")]
    Host {
        /// The role or app: `the log`, `builder`, `` app `status` ``.
        holder: String,
        /// The name it gives.
        found: Name,
    },
}
