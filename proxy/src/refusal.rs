//! [`Refusal`]: why the proxy refuses a connection, carried to it or accepted by it.

use std::io;

use locket::schema::Transient;
use wasip3::sockets::types::ErrorCode;

/// Why the proxy refuses a connection: one another proxy carries to it, or one it accepts on a
/// public port. A request of `locket:proxy` returns it as [`locket::schema::Error`], `retry` where
/// [`Transient::is_transient`] says so.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Refusal {
    /// The proxy serves no declaration yet.
    #[error("no declaration yet")]
    Undeclared,
    /// A connection carried here is for another host's proxy.
    #[error("this is not the proxy of `{0}`")]
    Elsewhere(String),
    /// No hostname of this host is forwarded to the port.
    #[error("no hostname of this host is forwarded to port {0}")]
    Unforwarded(u16),
    /// The port of this host's loopback address did not accept the connection.
    #[error("failed to connect to port {port} of this host")]
    Unreached {
        /// The port.
        port: u16,
        /// Why the connection failed.
        source: ErrorCode,
    },
    /// The connection failed after it was established.
    #[error("the connection failed")]
    Cut(#[from] io::Error),
    /// The proxy serves the most connections it serves at once ([`MOST`](crate::io::MOST)).
    #[error("{} connections are open", crate::io::MOST)]
    Busy,
}

impl Transient for Refusal {
    /// Returns whether the same connection may succeed later: before the first declaration,
    /// where the port or the connection failed, or while the proxy serves the most connections
    /// it serves at once. Every other refusal is decided by the
    /// declaration, which only a new deploy changes.
    fn is_transient(&self) -> bool {
        match self {
            Refusal::Undeclared | Refusal::Unreached { .. } | Refusal::Cut(_) | Refusal::Busy => {
                true
            }
            Refusal::Elsewhere(_) | Refusal::Unforwarded(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn a_refusal_is_retried_only_before_a_declaration_or_where_the_port_failed() {
        let unreached = Refusal::Unreached {
            port: 25,
            source: ErrorCode::ConnectionRefused,
        };
        assert_matches!(
            locket::schema::Error::from(unreached),
            locket::schema::Error::Retry(_)
        );
        assert_matches!(
            locket::schema::Error::from(Refusal::Undeclared),
            locket::schema::Error::Retry(_)
        );
        assert_matches!(
            locket::schema::Error::from(Refusal::Unforwarded(25)),
            locket::schema::Error::Reject(_)
        );
    }
}
