//! [`Accounts`]: `accounts/`, the directory of the module that holds the locket's provider
//! accounts, handed over whole.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use identity::{Root, Seed};
use nix::FileSystemObject;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::secret::Secret;
use crate::tree;

/// The directory of the locket's accounts, at the top of its directory.
pub const ACCOUNTS: &str = "accounts";

/// `accounts/`, as the declaration's directory holds it: read by the module that holds the
/// locket's accounts alone, whose grammar its files are. The core opens a sealed file there for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accounts {
    path: PathBuf,
    directory: FileSystemObject,
}

impl Accounts {
    /// Returns `accounts/` of the declaration `directory`, whose top is at `top`; an empty
    /// directory where it has none.
    pub(crate) fn new(top: &Path, directory: &FileSystemObject) -> Self {
        let directory = tree::within(directory, Path::new(ACCOUNTS))
            .cloned()
            .unwrap_or_else(|| FileSystemObject::Directory(BTreeMap::new()));
        Accounts {
            path: top.join(ACCOUNTS),
            directory,
        }
    }

    /// Returns the directory's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the directory as it was read, less what its ignore files exclude.
    #[must_use]
    pub fn directory(&self) -> &FileSystemObject {
        &self.directory
    }

    /// Opens the sealed file `file`, a path below `accounts/` ending in `.secret`, under `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if `file` is no sealed file's path, [`Error::Declared`] if it is absent or
    /// `root` does not open it, and [`Error::Sealed`] if it holds no sealed value.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, Seed};
    /// use declaration::{Accounts, Secret};
    ///
    /// let top = tempfile::tempdir()?;
    /// let root = Seed::<Root>::generate();
    /// let token: Secret = "accounts/github/token.secret".parse()?;
    /// token.write(&root, top.path(), b"a token")?;
    /// let accounts = Accounts::read(top.path())?;
    /// assert_eq!(*accounts.open(&root, "github/token.secret")?, b"a token");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn open(&self, root: &Seed<Root>, file: impl AsRef<Path>) -> Result<Zeroizing<Vec<u8>>> {
        let file = file.as_ref();
        let secret = Secret::try_from(Path::new(ACCOUNTS).join(file).as_path())?;
        let Some(FileSystemObject::Regular { contents, .. }) = tree::within(&self.directory, file)
        else {
            return Err(Error::declared(format!(
                "secret `{secret}` not found; seal it with `locket seal {secret}`"
            )));
        };
        secret.unseal(root, contents)
    }

    /// Reads `accounts/` of the declaration at `top`, less what its ignore files exclude.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] or [`Error::Ignore`] if the directory cannot be read.
    pub fn read(top: impl AsRef<Path>) -> Result<Self> {
        let top = top.as_ref();
        let path = top.join(ACCOUNTS);
        let directory = match fs_err::metadata(&path) {
            Ok(_) => tree::directory(&path)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                FileSystemObject::Directory(BTreeMap::new())
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Accounts { path, directory })
    }
}
