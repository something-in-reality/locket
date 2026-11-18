//! A host's managed files: each file of its imports' `home/` and `root/` trees, resolved onto the
//! host. A `~` expands onto every user that carries it, ownership and the directories on the way
//! follow from tree position and the host's class, a secret is rekeyed for the host, sealed again
//! under its seed with the associated data that opens it, and a plain file is a link to its store
//! copy. A host without a seed, a darwin host, manages plain files alone, and a secret among its
//! imports' files is refused.

use std::collections::BTreeMap;

use identity::{Host, Name, Sealed, Seed};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::host::{Class, Declared, ROOT, UserName};
use crate::tree::{self, Destination, Imports};

/// The mode a directory below a user's home is created with.
const OWNED: &str = "0700";

/// The mode a directory on the way to an absolute path is created with.
const SYSTEM: &str = "0755";

/// A file a host manages: where it lands, its owner and group, the directories created on the way,
/// and what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    /// Where the file lands, absolute.
    pub destination: String,
    /// The user that owns the file and the directories on the way.
    pub owner: String,
    /// The group the file and the directories on the way belong to.
    pub group: String,
    /// The directories created on the way, shallowest first.
    pub directories: Vec<Directory>,
    /// What the file holds.
    #[serde(flatten)]
    pub content: Content,
}

/// A directory created on the way to a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Directory {
    /// The directory, absolute.
    pub path: String,
    /// The mode it is created with, in octal.
    pub mode: String,
}

/// What a managed file holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    /// A file of the infra directory, by its infra-relative path, linked to its store copy.
    Source(String),
    /// A secret rekeyed for the host, which the host opens.
    Secret(RekeyedSecret),
}

/// A secret rekeyed for one host: sealed under the host's seed, with the associated data that
/// opens it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RekeyedSecret {
    /// The sealed bytes.
    pub sealed: Sealed,
    /// The associated data: the source, then the destination.
    pub associated_data: [String; 2],
}

impl RekeyedSecret {
    /// Opens the secret with `seed`, the seed of the host it was sealed for, under its associated
    /// data.
    ///
    /// # Errors
    ///
    /// [`identity::Error::Open`] when the secret was sealed for another host or changed after
    /// sealing.
    pub fn open(&self, seed: &Seed<Host>) -> identity::Result<Zeroizing<Vec<u8>>> {
        seed.open(
            &self.associated_data.each_ref().map(String::as_bytes),
            &self.sealed,
        )
    }
}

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
/// a secret; and whatever `rekey` refuses.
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
            for file in resolve(class, &managed.destination, import.carriers, content) {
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
fn resolve(
    class: Class,
    destination: &Destination,
    carriers: &[UserName],
    content: Content,
) -> Vec<File> {
    match destination {
        Destination::Home(below) => carriers
            .iter()
            .map(|user| {
                let home = format!("{}/{user}", class.homes());
                File {
                    destination: format!("{home}/{below}"),
                    owner: user.as_str().to_owned(),
                    group: class.users().to_owned(),
                    directories: directories(&home, ancestors(below), OWNED),
                    content: content.clone(),
                }
            })
            .collect(),
        // The top-level directory, such as `/etc` or `/var`, is the system's own, so the
        // directories created start below it.
        Destination::Absolute(below) => vec![File {
            destination: format!("/{below}"),
            owner: ROOT.to_owned(),
            group: class.root().to_owned(),
            directories: directories("", ancestors(below).skip(1), SYSTEM),
            content,
        }],
    }
}

/// Returns each of `relative` below `base` as a directory created at `mode`.
fn directories<'a>(
    base: &str,
    relative: impl Iterator<Item = &'a str>,
    mode: &str,
) -> Vec<Directory> {
    relative
        .map(|dir| Directory {
            path: format!("{base}/{dir}"),
            mode: mode.to_owned(),
        })
        .collect()
}

/// Returns the proper ancestors of a relative path, shallowest first.
fn ancestors(relative: &str) -> impl Iterator<Item = &str> {
    relative.match_indices('/').map(|(at, _)| &relative[..at])
}
