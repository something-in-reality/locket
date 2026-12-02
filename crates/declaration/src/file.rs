//! A host's managed files, from its imports' `home/` trees, and its named secrets, from its
//! modules' `secrets/` trees.

use std::collections::BTreeMap;

use identity::Name;
use protocol::process::{Content, File, RekeyedSecret, RelativePath, SecretName};

use crate::error::{Error, Result};
use crate::host::Declared;
use crate::tree::Imports;

/// Rekeys a secret for a host, given the source and the associated data it is sealed with: the
/// source, then the path below the home as the tree states it, or the named secret's name.
pub(crate) type Rekey<'a> = &'a mut dyn FnMut(&str, [&str; 2]) -> Result<RekeyedSecret>;

/// Returns every file `declared` manages on `host`, from its imports, in import order.
///
/// A `home/` file lands at its path below the home of each user that carries it, owned by that
/// user; each user's path has one source. A secret is rekeyed for the host by `rekey`, asked once
/// its path is claimed; a plain file is a link to its store copy.
///
/// # Errors
///
/// [`Error::Declared`] if two sources claim one user's path, [`Error::Topology`] if a path is not
/// relative of normal components, and the errors of `rekey`.
pub(crate) fn files(
    host: &Name,
    declared: &Declared,
    imports: &Imports,
    rekey: Rekey<'_>,
) -> Result<Vec<File>> {
    let mut files = Vec::new();
    let mut sources = BTreeMap::new();
    for import in declared.imports() {
        let contents = &imports[import];
        let users = import.users(&declared.users);
        for managed in &contents.files {
            let source = managed.source.as_str();
            let path = RelativePath::try_from(managed.path.clone())?;
            for user in users {
                if let Some(other) = sources.insert((user, path.clone()), source) {
                    return Err(Error::declared(format!(
                        "duplicate source for `~{user}/{path}` on host `{host}`: `{other}` and \
                         `{source}`"
                    )));
                }
            }
            if users.is_empty() {
                continue;
            }
            let content = if managed.sealed {
                Content::Secret(rekey(source, [source, &managed.home()])?)
            } else {
                Content::Source(managed.source.clone())
            };
            files.extend(users.iter().map(|owner| File {
                owner: owner.clone(),
                path: path.clone(),
                content: content.clone(),
            }));
        }
    }
    Ok(files)
}

/// Returns every named secret `declared` holds on `host`, from its modules' `secrets/` trees, by
/// name, each rekeyed for the host by `rekey` with its source and its name.
///
/// # Errors
///
/// [`Error::Declared`] if two sources declare one name, and the errors of `rekey`.
pub(crate) fn secrets(
    host: &Name,
    declared: &Declared,
    imports: &Imports,
    rekey: Rekey<'_>,
) -> Result<BTreeMap<SecretName, RekeyedSecret>> {
    let mut secrets = BTreeMap::new();
    let mut sources: BTreeMap<&SecretName, &str> = BTreeMap::new();
    for import in declared.imports() {
        for named in &imports[import].secrets {
            let source = named.source.as_str();
            if let Some(other) = sources.insert(&named.name, source) {
                return Err(Error::declared(format!(
                    "duplicate secret `{}` on host `{host}`: `{other}` and `{source}`",
                    named.name
                )));
            }
            let rekeyed = rekey(source, [source, named.name.as_str()])?;
            secrets.insert(named.name.clone(), rekeyed);
        }
    }
    Ok(secrets)
}
