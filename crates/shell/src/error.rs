//! The crate's [`Error`].

/// The result of a `shell` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error returned by a `shell` operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Writing a file that sshd reads failed, or encoding a key in OpenSSH's format failed.
    #[error("failed to write sshd's files")]
    Files(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The host presented a key other than the one derived from its seed.
    #[error("host key differs from the derived key")]
    HostKey,
    /// The host rejected the user key for the user.
    #[error("authentication rejected for user `{user}`")]
    Refused {
        /// The user.
        user: String,
    },
    /// The SSH connection failed before or after the user authenticated.
    #[error("ssh session failed")]
    Session(#[source] russh::Error),
    /// The host rejected the command, or the connection closed before the command exited.
    #[error("connection closed before the command exited")]
    Closed,
    /// Reading, writing or configuring the local terminal or the command's output failed.
    #[error("failed to read or write the terminal")]
    Terminal(#[source] std::io::Error),
    /// A command word contains a NUL byte, which a shell word cannot contain.
    #[error("failed to quote command argument")]
    Quote(#[from] shlex::QuoteError),
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Files(Box::new(error))
    }
}

impl From<ssh_key::Error> for Error {
    fn from(error: ssh_key::Error) -> Self {
        Self::Files(Box::new(error))
    }
}
