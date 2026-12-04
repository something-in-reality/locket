//! SSH into a host: `locket ssh`, the one way in.
//!
//! `locket ssh [USER@][LOCKET/]HOST [-- COMMAND...]` opens a shell on a host, or runs a command
//! there, as the local user unless `USER@` names another; `root` is permitted on a NixOS host
//! alone. The client is a [`Session`], russh's SSH client built into the binary, so nothing runs
//! OpenSSH's `ssh` and no `~/.ssh` file, agent or client configuration is read or written.
//!
//! # Authentication
//!
//! Both keys derive from the host's seed ([`Keys`]). The client holds the host to the host key
//! its seed derives, and refuses any other before a user authenticates, so no `known_hosts`
//! exists; it authenticates with the user key the seed derives, which the host's sshd accepts for
//! each of the host's users.
//!
//! # Key exchange
//!
//! Both ends are locket's, so the key exchange is `mlkem768x25519-sha256`, the hybrid of
//! ML-KEM-768 and X25519, alone: the client offers no other and the host's sshd accepts no other
//! (`KexAlgorithms`). A host whose sshd lacks it is refused at the handshake.
//!
//! # Shells and commands
//!
//! With no command on a terminal, the session is a PTY: the local terminal is raw until the
//! session ends, on every path, its size is followed, and SIGINT, SIGTERM, SIGHUP and SIGQUIT are
//! sent to the remote process. A command's words reach the host's shell quoted as words, and its
//! standard input, output and error are carried as bytes, so it pipes binary data. The remote
//! exit status is `locket ssh`'s, 128 plus the number of a signal that ended the command.
//!
//! # Transport
//!
//! A host serves [`ALPN`] with a [`Server`]: each iroh stream ([`open`]) is the standard input and
//! output of one `sshd -i` (inetd mode), so sshd listens on no port. From a Mac, its own guest is
//! reached through the hypervisor's `connect`, and over iroh when that does not answer: a guest's
//! vsock socket runs the hidden `locket sshd`, the one way into a guest whose process does not
//! serve, as a guest listens on no TCP port. `sshd` is the OpenSSH in locket's closure
//! (`LOCKET_OPENSSH` at build time), built with its configuration directory in the store, so it
//! reads nothing under `/etc/ssh`.
//!
//! Nothing runs OpenSSH's `ssh`, so nix's `ssh-ng://` store does not reach a host: a build on a
//! builder is a job (`locket build`).

mod error;
mod keys;
mod server;
mod session;

use std::path::{Path, PathBuf};

pub use error::{Error, Result};
pub use keys::Keys;
pub use server::Server;
pub use session::{Exit, Session, open};

/// The ALPN of ssh: one SSH connection on each stream.
pub const ALPN: net::Alpn = net::Alpn::from_static("locket/ssh/1");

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
fn holds(path: &Path, contents: &[u8], mode: u32) -> std::io::Result<bool> {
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
