//! The crate's error: a file sshd or ssh reads failing to write, and the stream to a host failing.

/// The result of an `ssh` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `ssh` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Writing a file, or relaying a stream, failed.
    #[error("failed to write ssh files or relay the stream")]
    Io(#[from] std::io::Error),
    /// Encoding a key in OpenSSH's format failed.
    #[error("failed to encode an SSH key")]
    Key(#[from] ssh_key::Error),
    /// Connecting to the host failed.
    #[error("failed to connect to host ssh")]
    Connect(#[from] iroh::endpoint::ConnectError),
    /// The connection to the host failed or closed.
    #[error("connection to host ssh failed")]
    Connection(#[from] iroh::endpoint::ConnectionError),
    /// A word of a command holds a NUL byte, which no shell word holds.
    #[error("failed to quote a command word")]
    Quote(#[from] shlex::QuoteError),
}
