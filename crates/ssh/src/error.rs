//! The crate's [`Error`].

/// The result of an `ssh` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `ssh` refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file sshd reads failed to write, or a key failed to encode in OpenSSH's format.
    #[error("failed to write sshd's files")]
    Files(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The host presented a key other than the one its seed derives.
    #[error("host key differs from the derived key")]
    HostKey,
    /// The host refused the user key for the user.
    #[error("authentication rejected for user `{user}`")]
    Refused {
        /// The user.
        user: String,
    },
    /// The SSH connection failed before or after the user authenticated.
    #[error("ssh session failed")]
    Session(#[source] russh::Error),
    /// The host refused to run the command, or the connection closed before it exited.
    #[error("connection closed before the command exited")]
    Closed,
    /// The local terminal or the command's output failed to read, write or set.
    #[error("failed to read or write the terminal")]
    Terminal(#[source] std::io::Error),
    /// A command word holds a NUL byte, which no shell word can.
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
