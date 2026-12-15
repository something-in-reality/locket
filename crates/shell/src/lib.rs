//! The remote shell: SSH to a host through its kernel. This crate contains the client that
//! `locket ssh` runs and the server that every host's kernel runs.
//!
//! The operator sends a request to the host's native component `shell` to open a session with one
//! stream in each direction, and [`Session`] speaks SSH over those streams as one of the host's
//! users. The client is russh, built into the binary, so OpenSSH's `ssh` is never run and no
//! `~/.ssh` file, agent or client configuration is read or written. [`Server`] manages the files
//! of the native component `shell`. Each session is one `sshd -i` process ([`sshd`] with
//! [`Server::arguments`]) whose standard input is the request's stream and whose standard output
//! is the response's stream, so sshd does not listen on any port. `sshd` is the OpenSSH in
//! locket's closure (`LOCKET_OPENSSH` at build time), run by its path there. It reads its
//! configuration from the server's directory and the closure, and nothing under `/etc/ssh`.
//!
//! # Authentication
//!
//! Each key belongs to a principal ([`ServerKeys`], [`ClientKeys`]): the host key is the key of
//! the host's component `shell`, and the user key is the operator's key. The client accepts only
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
mod server;
mod session;

use std::io;
use std::path::{Path, PathBuf};

pub use error::{Error, Result};
pub use keys::{ClientKeys, ServerKeys};
pub use server::Server;
pub use session::{Exit, Session};

/// Returns the path of the sshd [`Server`] runs.
#[must_use]
pub fn sshd() -> PathBuf {
    program("sshd")
}

/// The store path of the OpenSSH in locket's closure.
const OPENSSH: &str = env!("LOCKET_OPENSSH");

/// Returns the path of the OpenSSH program `name`.
fn program(name: &str) -> PathBuf {
    Path::new(OPENSSH).join("bin").join(name)
}

/// Atomically writes `contents` to `path` with `mode`, unless the file already contains them
/// with that mode.
fn write(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    // If the file cannot be read, it is written.
    if !holds(path, contents, mode).unwrap_or(false) {
        let mut file = atomic_write_file::AtomicWriteFile::open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.write_all(contents)?;
        file.commit()?;
    }
    Ok(())
}

/// Returns whether the file at `path` contains `contents` and has `mode`.
fn holds(path: &Path, contents: &[u8], mode: u32) -> io::Result<bool> {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt as _;

    let file = fs_err::File::open(path)?;
    let length = contents.len() as u64;
    let metadata = file.metadata()?;
    if metadata.permissions().mode() & 0o7777 != mode || metadata.len() != length {
        return Ok(false);
    }
    // The file may contain a private key, so read at most `contents.len()` bytes into a buffer
    // that is zeroized on drop.
    let mut held = zeroize::Zeroizing::new(Vec::with_capacity(contents.len()));
    file.take(length).read_to_end(&mut held)?;
    Ok(*held == contents)
}
