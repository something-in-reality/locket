//! [`Refusal`]: why the edge refuses a connection, carried to it or accepted by it.

use std::io;

use locket::schema::Transient;

/// Why the edge refuses a connection: one another edge carries to it, or one it accepts on a
/// public port. A request of `locket:edge`
/// returns it as [`locket::schema::Error`], `retry` where [`Transient::is_transient`] says so.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The edge serves no declaration yet.
    #[error("no declaration yet")]
    Undeclared,
    /// The locket has no edge.
    #[error("the locket has no edge")]
    Edgeless,
    /// A connection carried here is for another host's edge.
    #[error("this is not the edge of `{0}`")]
    Elsewhere(String),
    /// No hostname of this host is forwarded to the port.
    #[error("no hostname of this host is forwarded to port {0}")]
    Unforwarded(u16),
    /// This host is not the orderer, which alone answers a challenge.
    #[error("this host orders no certificate")]
    Unordering,
    /// This host is not an edge, the only host that reaches the internet.
    #[error("this host is not an edge")]
    Inland,
    /// The target did not accept the connection.
    #[error("failed to connect to {target}")]
    Unreached {
        /// The target, as `<host>:<port>`.
        target: String,
        /// Why the connection failed.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The connection failed after it was made.
    #[error("the connection failed")]
    Cut(#[from] io::Error),
}

impl Transient for Refusal {
    /// Returns whether the same connection may succeed later: before the first declaration, or
    /// where the target or the connection failed. Every other refusal is decided by the
    /// declaration, which only a new deploy changes.
    fn is_transient(&self) -> bool {
        match self {
            Refusal::Undeclared | Refusal::Unreached { .. } | Refusal::Cut(_) => true,
            Refusal::Edgeless
            | Refusal::Elsewhere(_)
            | Refusal::Unforwarded(_)
            | Refusal::Unordering
            | Refusal::Inland => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn a_refusal_is_retried_only_before_a_declaration_or_where_the_target_failed() {
        let unreached = Refusal::Unreached {
            target: "192.0.2.1:25".to_owned(),
            source: io::Error::from(io::ErrorKind::ConnectionRefused).into(),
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
            locket::schema::Error::from(Refusal::Unforwarded(22)),
            locket::schema::Error::Reject(_)
        );
    }
}
