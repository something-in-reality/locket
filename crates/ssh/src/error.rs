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
    #[error("failed to connect to `{host}`")]
    Connect {
        /// The host.
        host: EndpointId,
        /// What the connection refused.
        source: iroh::endpoint::ConnectError,
    },
    /// The stream to the host failed after it connected.
    #[error("failed to relay stream to `{host}`")]
    Relay {
        /// The host.
        host: EndpointId,
        /// What the stream refused.
        source: std::io::Error,
    },
    /// The stream to the host failed to open after it connected.
    #[error("failed to open a stream to {host}")]
    Open {
        /// The host.
        host: EndpointId,
        /// What the connection refused.
        source: iroh::endpoint::ConnectionError,
    },
    /// The host presented a key other than the one its seed derives.
    #[error("host key differs from the derived key")]
    HostKey,
    /// The SSH connection failed before the user authenticated.
    #[error("failed to open the ssh connection")]
    Handshake(#[source] russh::Error),
    /// The host refused the user key for the user.
    #[error("user `{user}` refused")]
    Refused {
        /// The user.
        user: String,
    },
    /// The SSH connection failed after the user authenticated.
    #[error("ssh session failed")]
    Session(#[source] russh::Error),
    /// The host refused to run the command or the shell.
    #[error("host refused to run the command")]
    Request,
    /// The connection closed before the command exited.
    #[error("connection closed before the command exited")]
    Lost,
    /// The command's output failed to write.
    #[error("failed to write the command's output")]
    Output(#[source] std::io::Error),
    /// The local terminal failed to read or set.
    #[error("failed to set the terminal")]
    Terminal(#[source] std::io::Error),
    /// A command word holds a NUL byte, which no shell word can.
    #[error("failed to quote a command word")]
    Quote(#[from] shlex::QuoteError),
}
