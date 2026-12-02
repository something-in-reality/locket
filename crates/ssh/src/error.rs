//! The crate's [`Error`].

use identity::EndpointId;

/// The result of an `ssh` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `ssh` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file ssh or sshd reads failed to write.
    #[error("failed to write ssh's files")]
    Write(#[from] std::io::Error),
    /// A key failed to encode in OpenSSH's format.
    #[error("failed to encode an SSH key")]
    Key(#[from] ssh_key::Error),
    /// The host was unreachable.
    #[error("failed to connect to {host}")]
    Connect {
        /// The host.
        host: EndpointId,
        /// What the connection refused.
        source: iroh::endpoint::ConnectError,
    },
    /// The stream to the host failed after it connected.
    #[error("failed to relay the stream to {host}")]
    Relay {
        /// The host.
        host: EndpointId,
        /// What the stream refused.
        source: std::io::Error,
    },
    /// A command word holds a NUL byte, which no shell word can.
    #[error("failed to quote a command word")]
    Quote(#[from] shlex::QuoteError),
}
