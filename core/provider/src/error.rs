//! [`Error`], what a provider, a driver or a requirement's parse fails with.

use identity::Name;

/// A provider's or driver's own error, carried as a source.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A `Result` of [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What a provider, a driver or a requirement's parse fails with.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An account or a machine did not answer.
    #[error("`{what}` is unavailable")]
    Unavailable {
        /// The account or machine.
        what: String,
        /// Why.
        #[source]
        source: BoxError,
    },
    /// An account, a machine or its file refused what was asked of it.
    #[error("`{what}` refused")]
    Refused {
        /// The account, machine or file.
        what: String,
        /// Why.
        #[source]
        source: BoxError,
    },
    /// A host's machine is reached on the locket's network alone.
    #[error("`{host}` is reached on the locket's network alone")]
    Unreachable {
        /// The host.
        host: Name,
    },
    /// A table under a kind is not one key holding a table.
    #[error("expected one kind holding a table, found {found}")]
    Table {
        /// What was found.
        found: String,
    },
    /// A DNS name does not parse.
    #[error("`{name}` is not a DNS name")]
    DomainName {
        /// The text.
        name: String,
        /// Why, where UTS #46 refused it.
        #[source]
        source: Option<idna::Errors>,
    },
    /// A port range does not parse.
    #[error("`{range}` is not a port or a range of ports `<from>-<to>`")]
    PortRange {
        /// The text.
        range: String,
    },
}

impl Error {
    /// Returns whether asking again may succeed.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Unavailable { .. } => true,
            Error::Refused { .. }
            | Error::Unreachable { .. }
            | Error::Table { .. }
            | Error::DomainName { .. }
            | Error::PortRange { .. } => false,
        }
    }
}
