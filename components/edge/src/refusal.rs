//! [`Refusal`]: why the edge refuses a connection, carried to it or accepted by it, or what a
//! client of its proxy asks for.

use std::io;

use locket::schema::edge::Destination;
use locket::schema::{Name, Transient};

/// Why the edge refuses a connection: one another edge carries to it, one it accepts on a public
/// port, or one a client of the proxy for host software asks for. A request of `locket:edge`
/// returns it as [`locket::schema::Error`], `retry` where [`Transient::is_transient`] says so.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Refusal {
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
    /// The connection failed after it was established.
    #[error("the connection failed")]
    Cut(#[from] io::Error),
    /// The edge serves the most connections it serves at once ([`MOST`](crate::io::MOST)).
    #[error("{} connections are open", crate::io::MOST)]
    Busy,
    /// A client of the proxy sent something other than a `CONNECT` request.
    #[error("the request is not a CONNECT request")]
    Unsupported,
    /// A client of the proxy presented no user and password.
    #[error("no credentials presented")]
    Uncredentialed,
    /// A client of the proxy presented the name of no unit of this host as its user.
    #[error("unknown unit `{0}`")]
    Unknown(String),
    /// A client of the proxy presented a unit's name with a password that is not the unit's
    /// token.
    #[error("the password presented for `{0}` is not its token")]
    Forged(Name),
    /// A unit asked the proxy for a destination its host does not list for it.
    #[error("`{unit}` may not reach `{destination}`")]
    Unlisted {
        /// The unit.
        unit: Name,
        /// The destination it asked for.
        destination: Destination,
    },
}

impl Transient for Refusal {
    /// Returns whether the same connection may succeed later: before the first declaration,
    /// where the target or the connection failed, or while the edge serves the most connections
    /// it serves at once. Every other refusal is decided by the
    /// declaration, which only a new deploy changes.
    fn is_transient(&self) -> bool {
        match self {
            Refusal::Undeclared | Refusal::Unreached { .. } | Refusal::Cut(_) | Refusal::Busy => {
                true
            }
            Refusal::Edgeless
            | Refusal::Elsewhere(_)
            | Refusal::Unforwarded(_)
            | Refusal::Unordering
            | Refusal::Inland
            | Refusal::Unsupported
            | Refusal::Uncredentialed
            | Refusal::Unknown(_)
            | Refusal::Forged(_)
            | Refusal::Unlisted { .. } => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn a_refusal_is_retried_only_before_a_declaration_or_where_the_target_failed() {
        let unit = Name::from_static("stalwart");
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
        let forged = Refusal::Forged(unit);
        assert_matches!(
            locket::schema::Error::from(forged),
            locket::schema::Error::Reject(_)
        );
    }
}
