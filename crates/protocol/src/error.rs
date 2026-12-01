//! The crate's error: roles, a topic and its writers, a declaration's builds, a closure's hash
//! and a managed file's path that fail to parse.

use identity::{Host, Id, Name};

use crate::topology::{Role, Topic};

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
    /// The text is other than the name of a topic a topology states the writers of.
    #[error(
        "invalid topic `{found}`: must be 1 to {} ASCII letters, digits, `_`, `-`, `.`, `#` and \
         `$`, and not reserved by belmont",
        log::MAX_TOPIC
    )]
    Topic {
        /// The text offered as a topic.
        found: String,
    },
    /// A topic's writers name a host the topology lacks.
    #[error("unknown host `{found}` as writer of `{topic}`")]
    Writer {
        /// The topic.
        topic: Topic,
        /// The name it gives.
        found: Name,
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
    /// A declaration's build names a builder its topology's roles lack.
    #[error("unknown builder `{found}` for the build of `{host}`")]
    Builder {
        /// The host the build is for.
        host: Name,
        /// The builder it names.
        found: Id<Host>,
    },
}
