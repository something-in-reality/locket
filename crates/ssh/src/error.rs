//! The crate's [`Error`].

/// The result of a session's operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error returned by a session's operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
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
    Terminal(#[from] std::io::Error),
    /// A command word contains a NUL byte, which a shell word cannot contain.
    #[error("failed to quote command argument")]
    Quote(#[from] shlex::QuoteError),
}
