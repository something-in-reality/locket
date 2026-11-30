//! The crate's error: a file sshd or ssh reads failing to write, and the stream to a host failing.

/// The result of an `exec` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `exec` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Writing a file, or relaying a stream, failed.
    #[error("writing sshd's or ssh's files, or relaying the stream")]
    Io(#[from] std::io::Error),
    /// Encoding a key in OpenSSH's format failed.
    #[error("encoding an SSH key in OpenSSH's format")]
    Key(#[from] ssh_key::Error),
    /// Connecting to the host failed.
    #[error("connecting to the host's exec")]
    Connect(#[from] iroh::endpoint::ConnectError),
    /// The connection to the host failed or closed.
    #[error("the connection to the host's exec")]
    Connection(#[from] iroh::endpoint::ConnectionError),
    /// A word of a command holds a NUL byte, which no shell word holds.
    #[error("quoting a command's words for the remote shell")]
    Quote(#[from] shlex::QuoteError),
}
