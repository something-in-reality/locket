//! A host's managed files, from its imports' `home/` trees.

use std::collections::BTreeMap;

use identity::Name;
use protocol::process::{File, RelativePath};

use crate::error::{Error, Result};
use crate::host::Declared;
use crate::tree::Imports;

/// Returns every file `declared` manages on `host`, from its imports, in import order.
///
/// A `home/` file lands at its path below the home of each user that carries it, owned by that
/// user, linked to its store copy; each user's path has one source.
///
/// # Errors
///
/// [`Error::Declared`] if two sources claim one user's path, and [`Error::Topology`] if a path is
/// not relative of normal components.
pub(crate) fn files(host: &Name, declared: &Declared, imports: &Imports) -> Result<Vec<File>> {
    let mut files = Vec::new();
    let mut sources = BTreeMap::new();
    for import in declared.imports() {
        let users = import.users(&declared.users);
        for managed in &imports[import].files {
            let source = managed.source.as_str();
            let path = RelativePath::try_from(managed.path.clone())?;
            for user in users {
                if let Some(other) = sources.insert((user, path.clone()), source) {
                    return Err(Error::declared(format!(
                        "duplicate source for `~{user}/{path}` on host `{host}`: `{other}` and \
                         `{source}`"
                    )));
                }
                files.push(File {
                    owner: user.clone(),
                    path: path.clone(),
                    source: managed.source.clone(),
                });
            }
        }
    }
    Ok(files)
}
