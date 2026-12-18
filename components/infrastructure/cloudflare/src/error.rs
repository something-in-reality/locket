//! [`Error`]: why the provider refused a zone's records or settings, or Cloudflare's response to
//! them.

use locket::schema::Transient;
use locket::schema::provider::dns::Kind;

/// Why the provider refused a zone's records or settings, or Cloudflare's response to them. A
/// request returns it as a `locket:kernel/types` error ([`Transient`]).
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A record's data does not match its type.
    #[error("invalid {kind} record data `{data}`")]
    Data {
        /// The record's type.
        kind: Kind,
        /// The data.
        data: String,
        /// Why a part of the data does not parse, if a part has a parser of its own.
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
    /// A record's name is not the zone's name and does not end with it after a dot.
    #[error("record `{name}` is not in zone `{zone}`")]
    Outside {
        /// The zone's name.
        zone: String,
        /// The record's name.
        name: String,
    },
    /// Cloudflare lists no zone of the account's name that the token has access to.
    #[error("token has no access to zone `{zone}`")]
    Inaccessible {
        /// The zone's name.
        zone: String,
    },
    /// The settings configure a thing that the zone does not have.
    #[error("zone `{zone}` has no {kind} `{name}`")]
    Absent {
        /// The zone's name.
        zone: String,
        /// The thing's kind.
        kind: String,
        /// The thing's name.
        name: String,
    },
    /// The settings are not the JSON of a zone's settings.
    #[error("invalid zone settings")]
    Settings(#[source] serde_json::Error),
    /// A change deletes a thing that exists as long as the zone does.
    #[error("{kind} `{name}` exists as long as the zone and cannot be deleted")]
    Undeletable {
        /// The thing's kind.
        kind: String,
        /// The thing's name.
        name: String,
    },
    /// Cloudflare's response contains a record that does not read as data of its type.
    #[error("failed to read record `{name}` in the response")]
    Unread {
        /// The record's name.
        name: String,
    },
}

impl Transient for Error {
    /// Returns `false`: the same records and settings are refused again, and Cloudflare answers
    /// the same request the same way.
    fn is_transient(&self) -> bool {
        false
    }
}
