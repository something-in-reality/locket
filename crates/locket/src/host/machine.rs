//! The machine on which Locket runs.

use std::{fs::Permissions, io, os::unix::fs::PermissionsExt, path::Path};

use anyhow::Result;
use tokio::io::{AsyncRead, AsyncWrite, empty};
use tokio::net::{TcpStream, UnixStream};
use tokio::{fs, process::Command};
use tokio_util::either::Either;

use crate::process::output;

/// The machine on which Locket runs. Nothing else in `host` reads or changes it.
pub(crate) trait Machine {
    /// Runs a program to its end with an input, and returns its output. The error is what it has
    /// printed.
    async fn pipe(
        &self,
        program: &str,
        arguments: &[&str],
        input: impl AsyncRead,
    ) -> Result<String>;

    /// Runs a program to its end, and returns its output. The error is what it has printed.
    async fn run(&self, program: &str, arguments: &[&str]) -> Result<String> {
        self.pipe(program, arguments, empty()).await
    }

    /// Returns the contents of a file, or `None` if it does not exist.
    async fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>>;

    /// Replaces a file, or removes it. Every user who can enter its directory can read it: `sshd`
    /// opens `authorized_keys` as the user who logs in.
    async fn write(&self, path: &Path, contents: Option<&[u8]>) -> io::Result<()>;

    /// Connects to `address`, the path of a Unix socket or an IP address with a port.
    async fn connect(&self, address: &str) -> io::Result<impl AsyncRead + AsyncWrite + Unpin>;
}

/// The machine of this process.
pub(crate) struct Native;

impl Machine for Native {
    async fn pipe(
        &self,
        program: &str,
        arguments: &[&str],
        input: impl AsyncRead,
    ) -> Result<String> {
        output(Command::new(program).args(arguments), input).await
    }

    async fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        match fs::read(path).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            contents => contents.map(Some),
        }
    }

    async fn write(&self, path: &Path, contents: Option<&[u8]>) -> io::Result<()> {
        let directory = path.parent().unwrap_or(path);
        fs::create_dir_all(directory).await?;
        let mode = Permissions::from_mode(0o644);
        let file = tempfile::Builder::new().permissions(mode).tempfile_in(directory)?;
        fs::write(&file, contents.unwrap_or_default()).await?;
        file.persist(path)?;
        if contents.is_none() { fs::remove_file(path).await } else { Ok(()) }
    }

    async fn connect(&self, address: &str) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
        if address.starts_with('/') {
            Ok(Either::Left(UnixStream::connect(address).await?))
        } else {
            Ok(Either::Right(TcpStream::connect(address).await?))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // r[host.login]
    #[tokio::test]
    async fn every_user_can_read_a_file() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("locket/authorized_keys");
        for contents in [&b"first"[..], b"second"] {
            Native.write(&file, Some(contents)).await.unwrap();
            assert_eq!(Native.read(&file).await.unwrap().unwrap(), contents);
            assert_eq!(fs::metadata(&file).await.unwrap().permissions().mode() & 0o777, 0o644);
        }
        Native.write(&file, None).await.unwrap();
        Native.write(&file, None).await.unwrap();
        assert_eq!(Native.read(&file).await.unwrap(), None);
    }
}
