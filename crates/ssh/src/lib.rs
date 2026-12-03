//! OpenSSH over iroh, the one way into a host.
//!
//! A host serves [`ALPN`] with a [`Server`]: each stream is the standard input and output of one
//! `sshd -i` (inetd mode), so sshd listens on no port. The client is OpenSSH's `ssh` with
//! `locket proxy` as its `ProxyCommand`, which joins its standard streams to a stream with
//! [`proxy`]. [`Client`] writes the client's configuration. [`Session`] is an SSH client of its
//! own over any stream, such as [`open`]'s. [`Keys`] are a host's SSH keys.
//!
//! `ssh` and `sshd` are the OpenSSH in locket's closure (`LOCKET_OPENSSH` at build time), built
//! with its configuration directory in the store, so neither reads `/etc/ssh`.

mod client;
mod error;
mod keys;
mod server;
mod session;

use std::path::{Path, PathBuf};

pub use client::{Client, proxy};
pub use error::{Error, Result};
pub use keys::Keys;
pub use server::Server;
pub use session::{Exit, Session, open};

/// The ALPN of ssh: one SSH connection on each stream.
pub const ALPN: &[u8] = b"locket/ssh/0";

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
