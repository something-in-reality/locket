//! exec: OpenSSH over iroh, the one way into a host.
//!
//! A host's process serves [`ALPN`] with a [`Server`]: each connection's stream is the standard
//! input and output of one `sshd -i`, the inetd mode in which sshd serves one connection on its
//! standard streams and listens on no port. The client is OpenSSH's `ssh`, whose `ProxyCommand` is
//! `belmont proxy`, which joins its standard streams to such a stream with [`proxy`]. [`Client`]
//! writes the client's configuration, and returns the `ssh` command that reads it.
//!
//! [`Keys`] are the SSH keys of one host, which its seed derives: the host key its sshd presents,
//! and the user key it authorizes for every user it carries and root. A host derives both from
//! its own seed, and a client from the root seed, so no key is generated or copied.
//!
//! The OpenSSH that runs, `ssh` and `sshd` alike, is the one in belmont's closure, whose store
//! path the build names in `BELMONT_OPENSSH`. It is built with its configuration directory in the
//! store, so it reads nothing under `/etc/ssh`.

mod client;
mod error;
mod keys;
mod server;

use std::path::{Path, PathBuf};

pub use client::{Client, proxy};
pub use error::{Error, Result};
pub use keys::Keys;
pub use server::Server;

/// The ALPN of exec: one SSH connection on each stream.
pub const ALPN: &[u8] = b"belmont/ssh/0";

/// The store path of the OpenSSH in belmont's closure.
const OPENSSH: &str = env!("BELMONT_OPENSSH");

/// Returns the path of the OpenSSH program `name`.
fn program(name: &str) -> PathBuf {
    Path::new(OPENSSH).join("bin").join(name)
}

/// Writes `contents` to `path` with `mode`, whole: [`identity::file::write`].
fn write(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    use std::io::Write as _;

    identity::file::write(path, mode, |file| file.write_all(contents))?;
    Ok(())
}
