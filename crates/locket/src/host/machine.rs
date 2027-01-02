//! The machine on which Locket runs.

use std::{
    fs::Permissions,
    io,
    os::unix::fs::{PermissionsExt, chown},
    path::{Path, PathBuf},
};

use anyhow::Result;
use tokio::io::{AsyncRead, AsyncSeek, AsyncWrite, empty};
use tokio::net::{TcpStream, UnixStream};
use tokio::{fs, process::Command};
use tokio_util::either::Either;

use crate::process::output;

/// The machine on which Locket runs. Nothing else in `host` reads or changes it.
pub(crate) trait Machine {
    /// Returns whether launchd and nix-darwin take the place of systemd and NixOS.
    fn is_mac(&self) -> bool {
        cfg!(target_os = "macos")
    }

    /// Runs a program to its end, and returns its output. The error is what it has printed.
    async fn run(&self, program: &str, arguments: &[&str]) -> Result<String>;

    /// Returns whether the store has a path and its closure.
    async fn has(&self, path: &Path) -> Result<bool>;

    /// Copies paths and their closures from the public caches to the store.
    async fn realise(&self, paths: &[PathBuf]) -> Result<()>;

    /// Adds the path of an archive to the store.
    async fn import(&self, archive: impl AsyncRead) -> Result<()>;

    /// Lets a profile lead to a path. The store keeps the paths of its generations.
    async fn set_profile(&self, profile: &str, path: &str) -> Result<()>;

    /// Returns the contents of a file, or `None` if it does not exist.
    async fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>>;

    /// Creates or replaces a file, which only root and `owner` can read, or everybody.
    async fn write(&self, path: &Path, contents: &[u8], owner: Option<&str>) -> io::Result<()>;

    /// Creates a file that has no name, and is removed when it is closed.
    fn temporary(&self) -> io::Result<impl AsyncRead + AsyncWrite + AsyncSeek + Unpin> {
        tempfile::tempfile().map(fs::File::from_std)
    }
}

/// Connects to `address`, the path of a Unix socket or an IP address with a port.
pub(crate) async fn connect(address: &str) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
    if address.starts_with('/') {
        Ok(Either::Left(UnixStream::connect(address).await?))
    } else {
        Ok(Either::Right(TcpStream::connect(address).await?))
    }
}

/// The machine of this process.
pub(crate) struct Native;

impl Machine for Native {
    async fn run(&self, program: &str, arguments: &[&str]) -> Result<String> {
        output(Command::new(program).args(arguments), empty()).await
    }

    async fn has(&self, path: &Path) -> Result<bool> {
        let check = ["--check-validity", "--print-invalid"];
        let invalid = output(Command::new("nix-store").args(check).arg(path), empty()).await?;
        Ok(invalid.is_empty())
    }

    async fn realise(&self, paths: &[PathBuf]) -> Result<()> {
        let mut realise = Command::new("nix-store");
        output(realise.arg("--realise").args(paths), empty()).await.map(drop)
    }

    async fn import(&self, archive: impl AsyncRead) -> Result<()> {
        output(Command::new("nix-store").arg("--import"), archive).await.map(drop)
    }

    async fn set_profile(&self, profile: &str, path: &str) -> Result<()> {
        fs::create_dir_all(Path::new(profile).parent().unwrap_or(Path::new("/"))).await?;
        self.run("nix-env", &["--profile", profile, "--set", path]).await.map(drop)
    }

    async fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        match fs::read(path).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            contents => contents.map(Some),
        }
    }

    async fn write(&self, path: &Path, contents: &[u8], owner: Option<&str>) -> io::Result<()> {
        let directory = path.parent().unwrap_or(path);
        fs::create_dir_all(directory).await?;
        // r[secret.owner]
        let file = tempfile::NamedTempFile::new_in(directory)?;
        fs::write(&file, contents).await?;
        let mut mode = 0o644;
        if let Some(owner) = owner {
            let id = self.run("id", &["-u", owner]).await.map_err(io::Error::other)?;
            chown(&file, Some(id.parse().map_err(io::Error::other)?), None)?;
            mode = 0o400;
        }
        fs::set_permissions(&file, Permissions::from_mode(mode)).await?;
        file.persist(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // r[host.login] r[secret.owner]
    #[tokio::test]
    async fn a_file_has_one_reader_or_all() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("mail/relay");
        let user = Native.run("id", &["-un"]).await.unwrap();
        for (contents, owner, mode) in [
            (&b"first"[..], None, 0o644),
            (b"second", Some(user.as_str()), 0o400),
            (b"third", Some(user.as_str()), 0o400),
        ] {
            Native.write(&file, contents, owner).await.unwrap();
            assert_eq!(Native.read(&file).await.unwrap().unwrap(), contents);
            assert_eq!(fs::metadata(&file).await.unwrap().permissions().mode() & 0o777, mode);
        }
        Native.write(&file, b"fourth", Some("no such user")).await.unwrap_err();
        assert_eq!(Native.read(&file).await.unwrap().unwrap(), b"third");
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    }
}
