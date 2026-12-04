//! The crate's [`Error`].

use identity::{Host, Id, Name};
use log::Prefix;
use nix::Platform;

/// The result of a `control` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `control` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `store` names a host the topology lacks.
    #[error("unknown host `{found}` in `store`")]
    Host {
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
    /// `store` names no host, whose first leads the log.
    #[error("missing host in `store`")]
    NoStore,
    /// `store` names a host twice.
    #[error("duplicate host `{found}` in `store`")]
    Twice {
        /// The name it gives twice.
        found: Name,
    },
    /// A unit runs on a host the topology lacks.
    #[error("unit `{unit}` of unknown host `{found}`")]
    UnitHost {
        /// The unit.
        unit: Name,
        /// The host it names.
        found: Id<Host>,
    },
    /// Two units share an id, or a host runs two units of one name.
    #[error("duplicate unit `{unit}`")]
    UnitTwice {
        /// The unit.
        unit: Name,
    },
    /// Two units are granted appends to one topic: the prefix of one holds a prefix of the other.
    #[error("prefix `{prefix}` of unit `{unit}` overlaps prefix `{other}` of unit `{owner}`")]
    Granted {
        /// The unit.
        unit: Name,
        /// Its prefix.
        prefix: Prefix,
        /// The unit granted the other prefix.
        owner: Name,
        /// The other prefix.
        other: Prefix,
    },
    /// The unit `builder`, which appends by the core's rule, is granted appends.
    #[error("unit `builder` of host `{host}` granted append to `{prefix}`")]
    BuilderGrant {
        /// The host it runs on.
        host: Id<Host>,
        /// A prefix it is granted.
        prefix: Prefix,
    },
    /// A unit is granted appends to a core topic, or under one, which the core alone writes.
    #[error("prefix `{prefix}` of unit `{unit}` overlaps a core topic")]
    Core {
        /// The unit.
        unit: Name,
        /// The prefix.
        prefix: Prefix,
    },
    /// A declaration names the build of a host its topology lacks.
    #[error("build of unknown host `{found}`")]
    Build {
        /// The host the build is for.
        found: Id<Host>,
    },
    /// A declaration names the build of a host whose platform no builder of the declaration has.
    #[error("no builder of platform `{platform}` for host `{host}`")]
    Unbuildable {
        /// The host the build is for.
        host: Name,
        /// Its platform.
        platform: Platform,
    },
    /// A job is of a platform no builder of the newest `Declaration` has.
    #[error("no builder on `{platform}`")]
    NoBuilder {
        /// The job's platform.
        platform: Platform,
    },
    /// An operator's signature is not the locket's over its endpoint id.
    #[error("signature of operator is not the locket's")]
    Signature(#[source] identity::Error),
    /// A declaration names first in `store` a host that was no store host, so holds no copy of
    /// the log ([`Ref::kept`](crate::fold::Ref::kept)).
    #[error("host `{host}` named first in `store` holds no copy of the log")]
    Unreplicated {
        /// The host named first.
        host: Name,
    },
}

impl Error {
    /// Returns what the error's reader can do, which follows it as its own `help:` line.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        match self {
            Error::Unbuildable { platform, .. } => Some(format!(
                "set `locket.builder.enable` on a host of platform `{platform}`"
            )),
            Error::Unreplicated { host } => Some(format!(
                "add `{host}` to `store` after the first host and deploy, then name it first"
            )),
            _ => None,
        }
    }
}
