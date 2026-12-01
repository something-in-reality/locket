//! exec: OpenSSH over iroh, the one way into a host.
//!
//! A host's process serves [`ALPN`] with a [`Server`]: each connection's stream is the standard
//! input and output of one `sshd -i`, the inetd mode in which sshd serves one connection on its
//! standard streams and listens on no port. The client is OpenSSH's `ssh`, whose `ProxyCommand` is
//! `belmont proxy`, which joins its standard streams to such a stream with [`proxy`]. [`Client`]
//! writes the client's configuration, and returns the `ssh` command that reads it. ssh shares one
//! connection between a user's sessions on a host, so the first session runs the `ProxyCommand`
//! and each later one opens a channel.
//!
//! [`Keys`] are the SSH keys of one host, which its seed derives: the host key its sshd presents,
//! and the user key it authorizes for every user it logs in. A host derives both from its seed,
//! and a client from the root seed, so no key is generated or copied.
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

/// Writes `contents` to `path` with `mode`, whole ([`identity::file::write`]), unless `path`
/// holds them with that mode already.
fn write(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    use std::io::Write as _;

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
    // The file may be a private key: its copy is as long as `contents`, and zeroed on drop.
    let mut held = zeroize::Zeroizing::new(Vec::with_capacity(contents.len()));
    file.take(length).read_to_end(&mut held)?;
    Ok(*held == contents)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use super::*;

    // A file that holds the contents with the mode stays the file it was; other contents, and
    // another mode, replace it.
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
