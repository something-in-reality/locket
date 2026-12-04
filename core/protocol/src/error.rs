//! The crate's [`Error`].

use identity::{Host, Id, Name};

use crate::topology::Role;
use log::Prefix;

/// The result of a `protocol` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Returns `names`, each in backticks, joined by commas.
fn quoted(names: &[Name]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    quoted.join(", ")
}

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
    #[error("missing host of role `store`")]
    NoStore,
    /// A role's list names a host twice.
    #[error("duplicate host `{found}` in role `{role}`")]
    Twice {
        /// The role.
        role: Role,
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
    /// A unit is granted appends to a core topic, which the core alone writes.
    #[error("prefix `{prefix}` of unit `{unit}` holds a core topic")]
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
    /// A declaration's build names a builder its topology's roles lack.
    #[error("unknown builder `{found}` for build of `{host}`")]
    Builder {
        /// The host the build is for.
        host: Name,
        /// The builder it names.
        found: Id<Host>,
    },
    /// An operator's signature is not the locket's over its endpoint id.
    #[error("signature of operator is not the locket's")]
    Signature(#[source] identity::Error),
    /// A declaration moves the log while the host that holds it, or the host it names, has no
    /// `Status` in the log ([`Ref::kept`](crate::fold::Ref::kept)).
    #[error(
        "host `{host}` has not reported to the log; deploy with `{held}` first in `store` first, \
         so `{host}` joins, then name `{named}` first in the next deploy"
    )]
    Unreported {
        /// The host with no `Status`.
        host: Name,
        /// The log's host in the newest `Declaration`.
        held: Name,
        /// The log's host the declaration names.
        named: Name,
    },
    /// A declaration assigns builds to a builder that runs no system with the `builder` role
    /// ([`Topology::building`](crate::Topology::building)).
    #[error(
        "host `{builder}` builds the systems of {} but runs no system with the `builder` role, so \
         nothing would build them: deploy first with `{builder}` in `builder` after a builder of \
         its platform that runs the role, which builds `{builder}`'s system with it, then deploy \
         this locket",
        quoted(.built)
    )]
    Unbuilt {
        /// The builder.
        builder: Name,
        /// The hosts whose systems it builds.
        built: Vec<Name>,
    },
}
