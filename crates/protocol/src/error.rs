//! The crate's error: roles, a declaration's builds, a closure's hash and a managed file's path
//! that fail to parse, and a host's endpoint that fails to bind its port.

use identity::{Host, Id, Name};

use crate::topology::Role;

/// The result of a `protocol` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `protocol` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A role names a host the topology lacks.
    #[error("unknown host `{found}` in role `{role}`")]
    Host {
        /// The role.
        role: Role,
        /// The name it gives.
        found: Name,
    },
    /// The text is other than a relative path of plain components.
    #[error("invalid path `{found}`: must be relative, without `.` or `..` components")]
    Path {
        /// The text offered as a path.
        found: String,
    },
    /// A role's list names a host twice.
    #[error("duplicate host `{found}` in role `{role}`")]
    Twice {
        /// The role.
        role: Role,
        /// The name it gives twice.
        found: Name,
    },
    /// The text is other than a closure's hash.
    #[error("invalid build hash `{found}`: must be 64 hex characters")]
    Closure {
        /// The text offered as a hash.
        found: String,
    },
    /// A declaration names the build of a host its topology lacks.
    #[error("build of unknown host `{found}`")]
    Build {
        /// The host the build is for.
        found: Id<Host>,
    },
    /// A host's endpoint failed to bind its UDP port ([`Relay::host`](crate::Relay::host)).
    #[error("failed to bind UDP port `{port}`")]
    Bind {
        /// The port.
        port: u16,
        /// What the endpoint's binding refused.
        source: iroh::endpoint::BindError,
    },
    /// A declaration's build names a builder its topology's roles lack.
    #[error("unknown builder `{found}` for the build of `{host}`")]
    Builder {
        /// The host the build is for.
        host: Name,
        /// The builder it names.
        found: Id<Host>,
    },
}
