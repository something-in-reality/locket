//! The entries beside a locket's file that no locket of its chain names, which `diff` notes:
//! every name is checked both ways, a name without its entry refused where it is read, and an
//! entry nothing names noted here.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use nix::FileSystemObject;

use crate::error::{Error, Result};
use crate::locket::Locket;
use crate::manifest::{self, Document};
use crate::tree::{self, Import, Root};

impl Locket {
    /// Returns each entry of `modules/` and `users/` that no locket of the chain names, by its
    /// path relative to the top of the locket's directory: a module no host and no
    /// `[locket] modules` lists, and a user no host lists.
    ///
    /// # Errors
    ///
    /// What the locket's own file returns, for another locket file of the chain.
    pub fn unnamed(&self) -> Result<Vec<PathBuf>> {
        let documents = documents(self.directory())?;
        let mut named = Vec::new();
        for document in &documents {
            named.extend(
                document
                    .locket
                    .modules
                    .iter()
                    .map(|m| Import::Module(m).path()),
            );
            for host in document.hosts.values() {
                named.extend(host.imports().map(|import| import.path()));
            }
        }
        let entries = [Root::Modules, Root::Users].into_iter().flat_map(|root| {
            let root = Path::new(<&str>::from(root));
            entries(self.directory(), root).map(move |name| root.join(name))
        });
        Ok(entries.filter(|path| !named.contains(path)).collect())
    }
}

/// Returns the names of the entries of the directory at `path` within `directory`, none where
/// there is none.
fn entries<'a>(directory: &'a FileSystemObject, path: &Path) -> impl Iterator<Item = &'a OsStr> {
    let entries = match tree::within(directory, path) {
        Some(FileSystemObject::Directory(entries)) => Some(entries.keys().map(OsString::as_os_str)),
        _ => None,
    };
    entries.into_iter().flatten()
}

/// Returns the file of each locket of `directory`, `locket.toml` or each `chain/<name>.toml`,
/// parsed.
fn documents(directory: &FileSystemObject) -> Result<Vec<Document>> {
    let regular = |path: &Path| match tree::within(directory, path) {
        Some(FileSystemObject::Regular { contents, .. }) => Some(contents),
        _ => None,
    };
    let listed = |path: &Path| {
        Ok(match tree::within(directory, path) {
            Some(FileSystemObject::Directory(entries)) => entries.keys().cloned().collect(),
            _ => Vec::new(),
        })
    };
    manifest::files(|path| regular(path).is_some(), listed)?
        .into_iter()
        .map(|path| {
            let contents = regular(&path).expect("a locket's file is a regular file");
            let text = std::str::from_utf8(contents).map_err(|_| {
                Error::declared(format!("invalid locket file `{}`", path.display()))
            })?;
            Document::parse(text, &path)
        })
        .collect()
}
