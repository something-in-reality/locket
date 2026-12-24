//! [`Error`]: why a controller did not read or change a provider's account.

use std::time::Duration;

use http::StatusCode;
use locket::schema::Transient;
use wasip3::http::types::ErrorCode;

use crate::http::Reason;

/// Why a controller did not read or change a provider's account.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid settings for {what}")]
    Settings {
        what: String,
        #[source]
        source: serde_json::Error,
    },
    /// The request is not valid HTTP.
    #[error("invalid request to `{uri}`")]
    Invalid {
        uri: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The host did not respond, or its response did not arrive whole.
    #[error("no response from {host}")]
    Unanswered {
        host: String,
        #[source]
        source: ErrorCode,
    },
    /// The host did not act on the request: its status is 429 or 503, or its reason means
    /// [`Means::Refused`](crate::http::Means::Refused).
    #[error("{host} refused the request with {}: {}", .status.as_u16(), .reason.message)]
    Refused {
        host: String,
        status: StatusCode,
        reason: Reason,
        /// The host's `Retry-After`, if it is a number of seconds.
        after: Option<Duration>,
    },
    /// Any other status that is no success. The same request may succeed later where it lacks a right, which
    /// somebody can give, or names what is not there yet, and after an error of the host's own.
    #[error("{host} answered {}: {}", .status.as_u16(), .reason.message)]
    Status {
        host: String,
        status: StatusCode,
        reason: Reason,
    },
    #[error("failed to decode response from {host}")]
    Decode {
        host: String,
        #[source]
        source: serde_json::Error,
    },
}

impl Transient for Error {
    fn is_transient(&self) -> bool {
        match self {
            Error::Unanswered { .. } | Error::Refused { .. } => true,
            Error::Status { status, .. } => {
                let later = [
                    StatusCode::UNAUTHORIZED,
                    StatusCode::FORBIDDEN,
                    StatusCode::NOT_FOUND,
                ];
                status.is_server_error() || later.contains(status)
            }
            Error::Settings { .. } | Error::Invalid { .. } | Error::Decode { .. } => false,
        }
    }
}
