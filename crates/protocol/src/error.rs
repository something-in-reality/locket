//! The crate's [`Error`].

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
    /// The text is not a value of the type it was parsed as.
    #[error("invalid `{found}`: expected {expected}")]
    Value {
        /// The type and its grammar.
        expected: &'static str,
        /// The text offered.
        found: String,
    },
    /// The roles name no store host, whose first holds the log.
    #[error("missing host of role `store`, whose first host holds the log")]
    NoStore,
    /// A role's list names a host twice.
    #[error("duplicate host `{found}` in role `{role}`")]
    Twice {
        /// The role.
        role: Role,
        /// The name it gives twice.
        found: Name,
    },
    /// A declaration names the build of a host its topology lacks.
    #[error("build of unknown host `{found}`")]
    Build {
        /// The host the build is for.
        found: Id<Host>,
    },
    /// A host's endpoint cannot bind its UDP port ([`Relay::host`](crate::Relay::host)).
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
