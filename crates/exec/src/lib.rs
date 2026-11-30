//! exec: commands and terminal sessions on a host, as one of its unix users, over iroh.
//!
//! [`Client`] reaches a host's exec. [`Client::run`] runs an argument vector in the user's login
//! environment with its stdin, stdout and stderr piped and returns its [`Status`];
//! [`Client::session`] opens the user's login shell in a local terminal, held by a session that
//! outlives the connection; [`Client::list`] returns the user's [`Session`]s.
//!
//! The `server` feature, on Linux and macOS, serves exec: [`server::Server`] is an iroh protocol
//! handler that answers the endpoints a function admits, for the users the host declares and root.
//! A command runs as `/bin/sh -l -c 'exec "$@"' sh <argv...>`: a login shell that loads the
//! environment and executes the vector unparsed. A session is `shpool attach` in a
//! pseudo-terminal, against the user's shpool daemon, which the host's composition runs as a
//! service of its own, a systemd unit or a launchd daemon, so sessions survive a restart of the
//! host process.

mod client;
mod error;
mod protocol;
#[cfg(feature = "server")]
pub mod server;

pub use client::Client;
pub use error::{Error, Result};
pub use protocol::{Session, Status};

/// The ALPN exec's protocol runs on.
pub const ALPN: &[u8] = b"belmont/exec/2";
