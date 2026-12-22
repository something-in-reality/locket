//! [`Error`]: why a provider did not read or change a vendor's account.

use std::time::Duration;

use http::StatusCode;
use locket::schema::Transient;
use wasip3::http::types::ErrorCode;

use crate::http::Reason;

/// Why a provider did not read or change a vendor's account: a plan the account refuses,
/// settings that do not parse, a request to the vendor's API that failed, or a response that is
/// an error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The account contains a thing with the name of a configured thing, and the locket does not
    /// own it.
    #[error("{kind} `{name}` is not owned by this locket: {found}")]
    Unowned {
        /// The thing's kind.
        kind: String,
        /// The thing's name.
        name: String,
        /// The state of the thing the account contains.
        found: String,
    },
    /// Settings that do not parse as the vendor's type.
    #[error("invalid settings for {what}")]
    Settings {
        /// What the settings are of, such as ``machine `forge` ``.
        what: String,
        /// Why they do not parse.
        #[source]
        source: serde_json::Error,
    },
    /// The request is not a valid HTTP request: its URI or a header's value is invalid.
    #[error("invalid request to `{uri}`")]
    Invalid {
        /// The request's URI.
        uri: String,
        /// Why the request is invalid.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The component is not connected for the request's host.
    #[error("permission denied: not connected for `{host}`")]
    Denied {
        /// The host.
        host: String,
    },
    /// The host did not respond, or its response did not arrive complete.
    #[error("no response from {host}")]
    Unanswered {
        /// The host.
        host: String,
        /// The failure `wasi:http` reported.
        #[source]
        source: ErrorCode,
    },
    /// The host refused the request without acting on it: it limited the rate (429, or a
    /// reason the host marks as a refusal) or was unavailable (503).
    #[error("{host} refused the request with {}: {}", .status.as_u16(), .reason.message)]
    Refused {
        /// The host.
        host: String,
        /// The status.
        status: StatusCode,
        /// The host's reason.
        reason: Reason,
        /// How long the host asked to wait before the request is sent again (`Retry-After` in
        /// seconds), if it asked.
        after: Option<Duration>,
    },
    /// The host answered with a status that is not a success, and did not refuse the request.
    #[error("{host} answered {}: {}", .status.as_u16(), .reason.message)]
    Status {
        /// The host.
        host: String,
        /// The status.
        status: StatusCode,
        /// The host's reason.
        reason: Reason,
    },
    /// The response's body is not the JSON of the expected type.
    #[error("failed to decode response from {host}")]
    Decode {
        /// The host.
        host: String,
        /// Why the body does not decode.
        #[source]
        source: serde_json::Error,
    },
}

impl Transient for Error {
    /// Returns whether the same request may succeed later: the host did not respond, it refused
    /// the request, or it failed (5xx). The same plan of the same things, and the same settings,
    /// are refused again.
    fn is_transient(&self) -> bool {
        match self {
            Error::Unanswered { .. } | Error::Refused { .. } => true,
            Error::Status { status, .. } => status.is_server_error(),
            Error::Unowned { .. }
            | Error::Settings { .. }
            | Error::Invalid { .. }
            | Error::Denied { .. }
            | Error::Decode { .. } => false,
        }
    }
}
