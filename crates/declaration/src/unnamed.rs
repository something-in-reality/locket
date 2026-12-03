//! The entries beside a locket's file that no locket of its chain names, which `diff` reports:
//! every name is checked both ways, a name without its entry refused where it is read, and an
//! entry nothing names reported here.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use nix::FileSystemObject;

use provision::Provider;

use crate::app::AppName;
use crate::error::{Error, Result};
use crate::host::Machine;
use crate::locket::Locket;
use crate::manifest::{CHAIN, Document, LOCKET, MANIFEST};
use crate::secret::TOKEN;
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
                            let provider = Path::new(provision::ACCOUNTS)
                                .join(Provider::GoogleCloud.to_string());
                            vec![
                                provider.join(format!("{}.toml", cloud.project())),
                                provider.join(TOKEN),
                            ]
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
        let projects = Path::new(provision::ACCOUNTS).join(Provider::GoogleCloud.to_string());
        let projects = entries(self.directory(), &projects).map(|name| projects.join(name));
        Ok(folders
            .chain(apps)
            .chain(projects)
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
    let single = Path::new(LOCKET);
    let files: Vec<(PathBuf, &[u8])> = match tree::within(directory, single) {
        Some(FileSystemObject::Regular { contents, .. }) => vec![(single.to_owned(), contents)],
        _ => match tree::within(directory, Path::new(CHAIN)) {
            Some(FileSystemObject::Directory(entries)) => entries
                .iter()
                .filter_map(|(name, object)| match object {
                    FileSystemObject::Regular { contents, .. }
                        if Path::new(name).extension().is_some_and(|e| e == MANIFEST) =>
                    {
                        Some((Path::new(CHAIN).join(name), contents.as_slice()))
                    }
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        },
    };
    files
        .into_iter()
        .map(|(path, contents)| {
            let text = std::str::from_utf8(contents).map_err(|_| {
                Error::declared(format!("invalid locket file `{}`", path.display()))
            })?;
            Document::parse(text, &path)
        })
        .collect()
}
