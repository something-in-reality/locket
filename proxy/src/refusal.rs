//! [`Refusal`]: why the proxy refuses a connection.

use std::io;

use locket::schema::Transient;
use wasip3::sockets::types::ErrorCode;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Refusal {
    #[error("no declaration yet")]
    Undeclared,
    /// A connection carried here is for another host's proxy.
    #[error("this is not the proxy of `{0}`")]
    Elsewhere(String),
    #[error("no hostname of this host is forwarded to port {0}")]
    Unforwarded(u16),
    #[error("failed to connect to port {port} of this host")]
    Unreached { port: u16, source: ErrorCode },
    #[error("the connection failed")]
    Cut(#[from] io::Error),
    #[error("{} connections are open", crate::io::MOST)]
    Busy,
}

impl Transient for Refusal {
    /// The others are decided by the declaration, which only a deploy changes.
    fn is_transient(&self) -> bool {
        match self {
            Refusal::Undeclared | Refusal::Unreached { .. } | Refusal::Cut(_) | Refusal::Busy => {
                true
            }
            Refusal::Elsewhere(_) | Refusal::Unforwarded(_) => false,
        }
    }
}
