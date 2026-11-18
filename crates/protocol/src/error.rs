//! The crate's error: roles that fail to parse.

use identity::Name;

use crate::topology::Role;

/// The result of a `protocol` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `protocol` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A role names a host the topology lacks.
    #[error("expected role `{role}` to name a host of the topology, found `{found}`")]
    Host {
        /// The role.
        role: Role,
        /// The name it gives.
        found: Name,
    },
    /// A role's list names a host twice.
    #[error("expected role `{role}` to name each host once, found `{found}` twice")]
    Twice {
        /// The role.
        role: Role,
        /// The name it gives twice.
        found: Name,
    },
}
