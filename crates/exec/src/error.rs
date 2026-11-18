//! The crate's error: the host refusing a request, the connection failing, and, on the server, a
//! request it refuses or a program it fails to start.

use std::path::PathBuf;

/// The result of an `exec` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `exec` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The host refused the request, for the reason it gave.
    #[error("the host refused the request: {reason}")]
    Refused {
        /// The host's reason.
        reason: String,
    },
    /// Connecting to the host failed.
    #[error("connecting to the host's exec")]
    Connect(#[from] iroh::endpoint::ConnectError),
    /// The connection failed or closed. A host closes the connection of an endpoint exec does not
    /// answer, and names the endpoint in the reason.
    #[error("talking to the host's exec")]
    Connection(#[from] irpc::Error),
    /// The host answered outside the protocol.
    #[error("expected the host to answer {expected}, found {found}")]
    Protocol {
        /// What the protocol answers at this point.
        expected: &'static str,
        /// What the host answered.
        found: &'static str,
    },
    /// Reading or writing a local stream or terminal failed.
    #[error("reading or writing the local terminal or streams")]
    Io(#[from] std::io::Error),
    /// The requested user is neither one the host declares nor root.
    #[error(
        "expected a user the host declares, or root, found `{user}`; declare `{user}` among the \
         host's users"
    )]
    User {
        /// The requested user.
        user: String,
    },
    /// The server runs as a user other than root and the requested user is another.
    #[error(
        "expected the server's own user `{own}`, found `{user}`; serving another user takes the \
         server running as root"
    )]
    Switch {
        /// The requested user.
        user: String,
        /// The user the server runs as.
        own: String,
    },
    /// A program the server runs is absent from its PATH.
    #[error(
        "expected `{program}` on the PATH of the unit serving exec; the exec NixOS module puts it there"
    )]
    Program {
        /// The program.
        program: &'static str,
        /// What the lookup found.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A program the server runs failed to start.
    #[error("starting `{program}`")]
    Spawn {
        /// The program.
        program: PathBuf,
        /// What starting it failed with.
        source: std::io::Error,
    },
    /// The user's shpool daemon answered no request.
    #[error(
        "expected shpool's daemon for `{user}` at {socket}, found it failing: {stderr}; start it \
         with `systemctl start shpool@{user}.socket`"
    )]
    Shpool {
        /// The user.
        user: String,
        /// The daemon's socket.
        socket: PathBuf,
        /// What `shpool` printed.
        stderr: String,
    },
    /// shpool's answer failed to parse.
    #[error("reading shpool's list of sessions")]
    Sessions(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// Opening or sizing a session's pseudo-terminal failed.
    #[cfg(all(feature = "server", target_os = "linux"))]
    #[error("opening the session's pseudo-terminal")]
    Terminal(#[from] pty_process::Error),
    /// The session a client asked to attach again is no longer listed: its shell exited.
    #[cfg(all(feature = "server", target_os = "linux"))]
    #[error("expected the session `{session}`, found it ended")]
    Ended {
        /// The session's name.
        session: String,
    },
    /// No session took the terminal: each detached session was taken first, and a new one ended
    /// before it attached.
    #[error("expected shpool to attach a session for `{user}`, found each attach ending first")]
    Attach {
        /// The user.
        user: String,
    },
}

impl Error {
    /// Returns whether the error is the connection to the host ending or failing to open: a
    /// session it ends is attached again.
    pub(crate) fn is_lost(&self) -> bool {
        matches!(
            self,
            Error::Connect(_) | Error::Connection(_) | Error::Protocol { .. }
        )
    }

    /// Returns the error and each of its sources, joined as one line: the reason a server sends.
    #[cfg(all(feature = "server", target_os = "linux"))]
    pub(crate) fn reason(&self) -> String {
        let mut reason = self.to_string();
        let mut source = std::error::Error::source(self);
        while let Some(error) = source {
            reason.push_str(": ");
            reason.push_str(&error.to_string());
            source = error.source();
        }
        reason
    }
}

impl From<rustix::io::Errno> for Error {
    /// Returns the errno as the [`std::io::Error`] it is.
    fn from(errno: rustix::io::Errno) -> Self {
        Error::Io(errno.into())
    }
}
