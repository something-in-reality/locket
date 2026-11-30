//! A host's managed files: each [`File`] of its imports' `home/` trees, resolved onto the host. A
//! file lands at its path below the home of every user that carries it, owned by that user; a
//! secret is rekeyed for the host, sealed again under its seed with the associated data that opens
//! it, and a plain file is a link to its store copy.

use std::collections::BTreeMap;

use identity::Name;
use protocol::process::{Content, File, RekeyedSecret, RelativePath};

use crate::error::{Error, Result};
use crate::host::{Class, Declared};
use crate::tree::Imports;

/// Rekeys a secret for a host, given the source and the associated data it is sealed with: the
/// source, then the path below the home as the tree states it.
pub(crate) type Rekey<'a> = &'a mut dyn FnMut(&str, [&str; 2]) -> Result<RekeyedSecret>;

/// Returns every file `declared` manages on `host`, a host of `class`, from its imports, in import
/// order: a `home/` file once per carrying user, and one source per user's path.
///
/// A secret holds what `rekey` returns for it, asked once a path is claimed for it.
///
/// # Errors
///
/// [`Error::Declared`] when two sources claim one user's path, [`Error::Topology`] when a path is
/// other than plain components, and whatever `rekey` refuses.
pub(crate) fn files(
    host: &Name,
    class: Class,
    declared: &Declared,
    imports: &Imports,
    rekey: Rekey<'_>,
) -> Result<Vec<File>> {
    let mut files = Vec::new();
    let mut sources = BTreeMap::new();
    for import in declared.imports(host, class) {
        let contents = &imports[import];
        let carriers = import.carriers(&declared.users);
        for managed in &contents.files {
            let source = managed.source.as_str();
            let path = RelativePath::try_from(managed.destination.clone())?;
            for user in carriers {
                if let Some(other) = sources.insert((user, path.clone()), source) {
                    return Err(Error::declared(format!(
                        "host `{host}`: expected one source for `~{user}/{path}`, found `{other}` \
                         and `{source}`"
                    )));
                }
            }
            if carriers.is_empty() {
                continue;
            }
            let content = if managed.sealed {
                Content::Secret(rekey(source, [source, &managed.home()])?)
            } else {
                Content::Source(managed.source.clone())
            };
            files.extend(carriers.iter().map(|owner| File {
                owner: owner.clone(),
                path: path.clone(),
                content: content.clone(),
            }));
        }
    }
    Ok(files)
}
