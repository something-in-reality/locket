//! The client of the remote shell: SSH to a host through its kernel, as `locket ssh` runs it.
//!
//! The operator sends a request to the host's component that exports `locket:shell/shell` to
//! open a session with one stream in each direction, and [`Session`] speaks SSH over those
//! streams as one of the host's users. The client is russh, built into the binary, so OpenSSH's
//! `ssh` is never run and no `~/.ssh` file, agent or client configuration is read or written. On
//! the host, each session is one `sshd -i` whose standard input and output are the request's
//! streams, so sshd listens on no port.
//!
//! # Authentication
//!
//! Each key belongs to a principal ([`ClientKeys`]): the host key is the key the host's shell
//! component derives for its sshd, and the user key is the operator's key. The client accepts only
//! that host key, checked before a user authenticates, so no `known_hosts` file exists. It
//! authenticates with the operator's key, which the host's sshd accepts for each of the host's
//! users.
//!
//! # Shells and commands
//!
//! With no command and a terminal on standard input, the session uses a PTY. The local terminal
//! stays in raw mode until the session ends, on every exit path, its size changes are forwarded,
//! and SIGINT, SIGTERM, SIGHUP and SIGQUIT are sent to the remote process. A command's words are
//! quoted for the host's shell, and its standard streams carry bytes unchanged. [`Exit::code`] is
//! the remote exit status, or 128 plus the number of the signal that terminated the command.

mod error;
mod keys;
mod session;

pub use error::{Error, Result};
pub use keys::ClientKeys;
pub use session::{Exit, Session};
