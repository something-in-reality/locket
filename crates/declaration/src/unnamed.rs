//! The entries beside a locket's file that no locket of its chain names, which `diff` reports:
//! every name is checked both ways, a name without its entry refused where it is read, and an
//! entry nothing names reported here.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use nix::FileSystemObject;

use crate::accounts::{GOOGLE_CLOUD, account};
use crate::app::AppName;
use crate::error::{Error, Result};
use crate::host::Machine;
use crate::locket::Locket;
use crate::manifest::{self, Document};
use crate::secret::Secret;
use crate::tree::{self, Import, Root};

impl Locket {
    /// Returns each entry beside the locket's file that no locket of its chain names, by its
    /// path relative to the top of the locket's directory: a module of `modules/` no host and no
    /// `[locket] modules` lists, a user of `users/` and an app of `apps/` no host lists, and a
    /// project of `accounts/google-cloud/` no cloud host names, its `token.secret` named with any
    /// project.
    ///
    /// # Errors
    ///
    /// What [`Document::parse`] returns for a locket file of the chain.
    pub fn unnamed(&self) -> Result<Vec<PathBuf>> {
        let documents = documents(self.directory())?;
        let token = PathBuf::from(Secret::token(GOOGLE_CLOUD).to_string());
        let hosts: Vec<_> = documents
            .iter()
            .flat_map(|document| document.hosts.values())
            .collect();
        let named = |path: PathBuf| -> Option<PathBuf> {
            let own = documents
                .iter()
                .flat_map(|document| &document.locket.modules);
            let listed = own
                .map(|module| Import::Module(module).path())
                .any(|named| named == path)
                || hosts.iter().any(|host| {
                    let modules = host
                        .modules
                        .iter()
                        .map(|module| Import::Module(module).path());
                    let users = host.users.iter().map(|user| Import::User(user).path());
                    let apps = host.apps.iter().map(AppName::path);
                    let accounts = match &host.machine {
                        Machine::Cloud(cloud) => {
                            vec![account(GOOGLE_CLOUD, cloud.project()), token.clone()]
                        }
                        Machine::Own(_) | Machine::Guest(_) => Vec::new(),
                    };
                    { modules }
                        .chain(users)
                        .chain(apps)
                        .chain(accounts)
                        .any(|named| named == path)
                });
            (!listed).then_some(path)
        };
        let folders = [Root::Modules, Root::Users].into_iter().flat_map(|root| {
            let root = Path::new(<&str>::from(root));
            entries(self.directory(), root).map(move |name| root.join(name))
        });
        let apps = self.apps().keys().map(AppName::path);
        let projects = (self.projects().keys()).map(|project| account(GOOGLE_CLOUD, project));
        let held = tree::within(self.directory(), &token).map(|_| token.clone());
        Ok(folders
            .chain(apps)
            .chain(projects)
            .chain(held)
            .filter_map(named)
            .collect())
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

/// Returns the file of each locket of `directory`: `locket.toml`, or each `chain/<name>.toml`,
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
