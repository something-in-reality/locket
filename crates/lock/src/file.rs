//! A host's managed files: each [`File`] of its imports' `home/` and `root/` trees, resolved onto
//! the host. A `~` expands onto every user that carries it, ownership and the directories on the way
//! follow from tree position and the host's class, a secret is rekeyed for the host, sealed again
//! under its seed with the associated data that opens it, and a plain file is a link to its store
//! copy. A host without a seed, a darwin host, manages plain files alone, and a secret among its
//! imports' files is refused.

use std::collections::BTreeMap;

use identity::{Name, UserName};
use protocol::process::{AbsolutePath, Content, Directory, File, Mode, RekeyedSecret};

use crate::error::{Error, Result};
use crate::host::{Class, Declared, ROOT};
use crate::tree::{self, Destination, Imports};

/// Rekeys a secret for a host, given the source and the associated data it is sealed with: the
/// source, then the destination as the tree states it.
pub(crate) type Rekey<'a> = &'a mut dyn FnMut(&str, [&str; 2]) -> Result<RekeyedSecret>;

/// Returns every file `declared` manages on `host`, a host of `class`, from its imports, in import
/// order: a `home/` file once per carrying user, an absolute one once, and one source per
/// destination.
///
/// A secret holds what `rekey` returns for it. A host without `rekey` is a darwin host, which
/// holds no seed.
///
/// # Errors
///
/// [`Error::Declared`] when two sources claim one destination, or a host without `rekey` manages
/// a secret; and whatever `rekey` and [`resolve`] refuse.
pub(crate) fn files(
    host: &Name,
    class: Class,
    declared: &Declared,
    imports: &Imports,
    mut rekey: Option<Rekey<'_>>,
) -> Result<Vec<File>> {
    let mut files = Vec::new();
    let mut sources = BTreeMap::new();
    for import in declared.imports() {
        let carried = !import.carriers.is_empty();
        let contents = &imports[(import.root, import.name)];
        for managed in &contents.files {
            if !tree::lands(import.root, managed.destination.tree(), carried) {
                continue;
            }
            let content = match (managed.sealed, &mut rekey) {
                (false, _) => Content::Source(managed.source.clone()),
                (true, None) => {
                    return Err(Error::declared(format!(
                        "host `{host}`: expected plain files on a darwin host, found the secret \
                         `{}`; darwin hosts take no secrets yet",
                        managed.source
                    )));
                }
                (true, Some(rekey)) => {
                    let destination = managed.destination.to_string();
                    Content::Secret(rekey(&managed.source, [&managed.source, &destination])?)
                }
            };
            for file in resolve(class, &managed.destination, import.carriers, content)? {
                let source = managed.source.as_str();
                if let Some(other) = sources.insert(file.destination.clone(), source) {
                    return Err(Error::declared(format!(
                        "host `{host}`: expected one source for `{}`, found `{other}` and \
                         `{source}`",
                        file.destination
                    )));
                }
                files.push(file);
            }
        }
    }
    Ok(files)
}

/// Resolves one managed file onto a host of `class`, holding `content`: a home destination once
/// per carrier, owned by that user, and an absolute destination once, owned by root.
///
/// # Errors
///
/// [`Error::Topology`] holding the path the tree states when it is other than plain components.
fn resolve(
    class: Class,
    destination: &Destination,
    carriers: &[UserName],
    content: Content,
) -> Result<Vec<File>> {
    match destination {
        Destination::Home(below) => carriers
            .iter()
            .map(|user| {
                let home = format!("{}/{user}", class.homes());
                Ok(File {
                    destination: AbsolutePath::try_from(format!("{home}/{below}"))?,
                    owner: user.as_str().to_owned(),
                    group: class.users().to_owned(),
                    directories: directories(&home, ancestors(below), Mode::Owned)?,
                    content: content.clone(),
                })
            })
            .collect(),
        // The top-level directory, such as `/etc` or `/var`, is the system's own, so the
        // directories created start below it.
        Destination::Absolute(below) => Ok(vec![File {
            destination: AbsolutePath::try_from(format!("/{below}"))?,
            owner: ROOT.to_owned(),
            group: class.root().to_owned(),
            directories: directories("", ancestors(below).skip(1), Mode::System)?,
            content,
        }]),
    }
}

/// Returns each of `relative` below `base` as a directory created at `mode`.
fn directories<'a>(
    base: &str,
    relative: impl Iterator<Item = &'a str>,
    mode: Mode,
) -> Result<Vec<Directory>> {
    let directory = |dir| {
        let path = AbsolutePath::try_from(format!("{base}/{dir}"))?;
        Ok(Directory { path, mode })
    };
    relative.map(directory).collect()
}

/// Returns the proper ancestors of a relative path, shallowest first.
fn ancestors(relative: &str) -> impl Iterator<Item = &str> {
    relative.match_indices('/').map(|(at, _)| &relative[..at])
}
