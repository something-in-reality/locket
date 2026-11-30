//! A host's managed files: each [`File`] of its imports' `home/` trees, resolved onto the host. A
//! file lands below the home of every user that carries it, owned by that user, with the
//! directories on the way; a secret is rekeyed for the host, sealed again under its seed with the
//! associated data that opens it, and a plain file is a link to its store copy.

use std::collections::BTreeMap;

use identity::Name;
use protocol::process::{AbsolutePath, Content, Directory, File, Mode, RekeyedSecret};

use crate::error::{Error, Result};
use crate::host::{Class, Declared};
use crate::tree::Imports;

/// Rekeys a secret for a host, given the source and the associated data it is sealed with: the
/// source, then the destination as the tree states it.
pub(crate) type Rekey<'a> = &'a mut dyn FnMut(&str, [&str; 2]) -> Result<RekeyedSecret>;

/// Returns every file `declared` manages on `host`, a host of `class`, from its imports, in import
/// order: a `home/` file once per carrying user, and one source per destination.
///
/// A secret holds what `rekey` returns for it, asked once a destination is claimed for it.
///
/// # Errors
///
/// [`Error::Declared`] when two sources claim one destination, [`Error::Topology`] when a path is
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
            let mut placed = Vec::with_capacity(carriers.len());
            for user in carriers {
                let home = format!("{}/{user}", class.homes());
                let destination =
                    AbsolutePath::try_from(format!("{home}/{}", managed.destination))?;
                if let Some(other) = sources.insert(destination.clone(), source) {
                    return Err(Error::declared(format!(
                        "host `{host}`: expected one source for `{destination}`, found `{other}` \
                         and `{source}`"
                    )));
                }
                placed.push((user, home, destination));
            }
            if placed.is_empty() {
                continue;
            }
            let content = if managed.sealed {
                Content::Secret(rekey(source, [source, &managed.home()])?)
            } else {
                Content::Source(managed.source.clone())
            };
            for (user, home, destination) in placed {
                files.push(File {
                    destination,
                    owner: user.as_str().to_owned(),
                    group: class.users().to_owned(),
                    directories: directories(&home, &managed.destination)?,
                    content: content.clone(),
                });
            }
        }
    }
    Ok(files)
}

/// Returns each proper ancestor of `below`, a path below `home`, as a directory its owner alone
/// reads, shallowest first.
fn directories(home: &str, below: &str) -> Result<Vec<Directory>> {
    below
        .match_indices('/')
        .map(|(at, _)| {
            let path = AbsolutePath::try_from(format!("{home}/{}", &below[..at]))?;
            Ok(Directory {
                path,
                mode: Mode::Owned,
            })
        })
        .collect()
}
