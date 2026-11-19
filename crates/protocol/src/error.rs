//! The crate's error: roles, a topic and its writers, a declaration's builds, a closure's hash
//! and a managed file's path that fail to parse.

use identity::{Host, Id, Name};

use crate::topology::{Role, Topic};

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
    /// The text is other than an absolute path of plain components.
    #[error(
        "expected an absolute path whose components are other than `.` and `..`, found `{found}`"
    )]
    Path {
        /// The text offered as a path.
        found: String,
    },
    /// The text is other than the name of a topic a topology states the writers of.
    #[error(
        "expected a topic of 1 to {} ASCII letters, digits, `_`, `-`, `.`, `#` and `$` that is none of \
         belmont's own records', found `{found}`",
        log::MAX_TOPIC
    )]
    Topic {
        /// The text offered as a topic.
        found: String,
    },
    /// A topic's writers name a host the topology lacks.
    #[error("expected a writer of `{topic}` to be a host of the topology, found `{found}`")]
    Writer {
        /// The topic.
        topic: Topic,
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
    /// The text is other than a closure's hash.
    #[error("expected a closure's hash as 64 hex characters, found `{found}`")]
    Closure {
        /// The text offered as a hash.
        found: String,
    },
    /// A declaration names the build of a host its topology lacks.
    #[error("expected the build of a host of the topology, found a build of `{found}`")]
    Build {
        /// The host the build is for.
        found: Id<Host>,
    },
    /// A declaration's build names a builder its topology's roles lack.
    #[error("expected the build of `{host}` to name a builder of the topology, found `{found}`")]
    Builder {
        /// The host the build is for.
        host: Name,
        /// The builder it names.
        found: Id<Host>,
    },
}
