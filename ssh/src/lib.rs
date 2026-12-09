//! The remote shell: SSH into a host through its kernel, the client `locket ssh` runs and the
//! server every host's kernel serves.
//!
//! The operator sends a host's native component `ssh` a [`schema::ssh::Open`] request with a
//! stream each way, and [`Session`] speaks SSH over those streams as one of the host's users:
//! russh's client, built into the binary, so nothing runs OpenSSH's `ssh` and no `~/.ssh` file,
//! agent or client configuration is read or written. [`Server`] is the native component `ssh`:
//! each session is one `sshd -i`, run through a [`Spawn`], whose standard input is the request's
//! stream and whose standard output is the response's, so sshd listens on no port. The kernel
//! admits a session where the declaration routes the sender's import of [`schema::ssh::Open`]
//! to `ssh`, or the operator sends it. `sshd` is the OpenSSH in locket's closure
//! (`LOCKET_OPENSSH` at build time), run by its path there; it reads its configuration from the
//! server's directory and the closure, nothing under `/etc/ssh`.
//!
//! # Authentication
//!
//! Both keys derive from the host's seed ([`Keys`]). The client accepts the host key the seed
//! derives and no other, before a user authenticates, so no `known_hosts` exists; it
//! authenticates with the user key the seed derives, which the host's sshd accepts for each of
//! the host's users.
//!
//! # Shells and commands
//!
//! With no command and a terminal on standard input, the session is a PTY: the local terminal is
//! raw until the session ends, on every path, its size is followed, and SIGINT, SIGTERM, SIGHUP
//! and SIGQUIT are sent to the remote process. A command's words reach the host's shell quoted,
//! and its standard streams carry bytes as they are. [`Exit::code`] is the remote exit status, or
//! 128 plus the number of the signal that ended the command.

mod error;
mod keys;
mod server;
mod session;

use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use bytes::Bytes;
use futures::Stream;
use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite};

pub use error::{Error, Result};
pub use keys::Keys;
pub use server::Server;
pub use session::{Exit, Session};

/// The bytes of a session's stream, in order, and how it ended: clean where it yields no more,
/// and with the error it yields last otherwise.
pub type Pipe = Pin<Box<dyn Stream<Item = schema::Result<Bytes>> + Send>>;

/// How `ssh` runs sshd: a program of the host, by its path, with its standard streams.
pub trait Spawn: Send + Sync + 'static {
    /// Starts `program` with `arguments`.
    ///
    /// # Errors
    ///
    /// Returns the error of a program that does not start.
    fn spawn(&self, program: &Path, arguments: &[String]) -> io::Result<Child>;
}

/// A program started.
pub struct Child {
    /// Its standard input, closed when dropped.
    pub stdin: Pin<Box<dyn AsyncWrite + Send>>,
    /// Its standard output.
    pub stdout: Pin<Box<dyn AsyncRead + Send>>,
    /// Its standard error.
    pub stderr: Pin<Box<dyn AsyncRead + Send>>,
    /// Its exit status, once it exits.
    pub status: BoxFuture<'static, io::Result<i32>>,
}

impl std::fmt::Debug for Child {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Child").finish_non_exhaustive()
    }
}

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

/// Writes `contents` to `path` with `mode` atomically, unless the file already holds them with
/// that mode.
fn write(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    use std::io::Write as _;

    // A file that fails to read is written.
    if !holds(path, contents, mode).unwrap_or(false) {
        identity::file::write(path, mode, |file| file.write_all(contents))?;
    }
    Ok(())
}

/// Returns whether the file at `path` holds `contents` with `mode`.
fn holds(path: &Path, contents: &[u8], mode: u32) -> io::Result<bool> {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt as _;

    let file = fs_err::File::open(path)?;
    let length = contents.len() as u64;
    let metadata = file.metadata()?;
    if metadata.permissions().mode() & 0o7777 != mode || metadata.len() != length {
        return Ok(false);
    }
    // The file may hold a private key: read at most `contents.len()` bytes, zeroized on drop.
    let mut held = zeroize::Zeroizing::new(Vec::with_capacity(contents.len()));
    file.take(length).read_to_end(&mut held)?;
    Ok(*held == contents)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use super::*;

    // A file is replaced only if its contents or mode differ.
    #[test]
    fn write_replaces_a_file_only_when_it_differs() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("key");
        let file = || std::fs::metadata(&path).expect("the file");
        write(&path, b"a key", 0o600).expect("a write");
        let first = file().ino();
        write(&path, b"a key", 0o600).expect("the same again");
        assert_eq!(file().ino(), first);

        write(&path, b"b key", 0o600).expect("other contents");
        let second = file().ino();
        assert_ne!(second, first);
        assert_eq!(std::fs::read(&path).expect("the contents"), b"b key");

        write(&path, b"b key", 0o644).expect("another mode");
        assert_ne!(file().ino(), second);
        assert_eq!(file().permissions().mode() & 0o777, 0o644);
    }
}
