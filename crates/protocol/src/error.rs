//! The crate's error: a topology that fails to parse.

use identity::Name;

/// The result of a `protocol` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `protocol` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A role names a host the topology lacks.
    #[error("expected {holder} to name a host of the topology, found `{found}`")]
    Host {
        /// The role: `the log`, `object` or `builder`.
        holder: &'static str,
        /// The name it gives.
        found: Name,
    },
}
