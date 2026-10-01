//! What a host places: each file its selections' trees place, resolved onto the host. A `~`
//! expands onto every user that carries it, ownership and the directories on the way follow from
//! tree position, and a sealed source is the copy sealed for the host, with the associated data
//! that opens it.

use std::collections::BTreeMap;

use identity::{Name, Sealed};
use serde::Serialize;

use crate::error::{Error, Result};
use crate::host::{Declared, ROOT, UserName};
use crate::tree::{self, Destination, Selections};

/// The mode a directory below a user's home is created with.
const OWNED: &str = "0700";

/// The mode a directory on the way to an absolute path is created with.
const SYSTEM: &str = "0755";

/// The mode a sealed file's plaintext lands at.
const SEALED: &str = "0600";

/// The group a user's files belong to.
const USERS: &str = "users";

/// A file a host places: where it lands, its owner and group, the directories created on the way,
/// and what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Directory {
    /// The directory, absolute.
    pub path: String,
    /// The mode it is created with, in octal.
    pub mode: String,
}

/// What a placed file holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    /// A file of the repository, by its repository-relative path, placed as it is.
    Source(String),
    /// A copy sealed for the host, and the mode, in octal, its plaintext lands at.
    Sealed {
        /// The copy.
        #[serde(flatten)]
        copy: SealedCopy,
        /// The plaintext's mode.
        mode: String,
    },
}

/// A copy sealed for one host, and the associated data that opens it under the host's seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct SealedCopy {
    /// The sealed bytes.
    pub copy: Sealed,
    /// The associated data, one part per entry.
    pub associated_data: Vec<String>,
}

/// A file a host places before its content is read: what authoring seals and opening reads.
#[derive(Debug)]
pub(crate) struct Placement<'a> {
    /// The file's repository-relative source.
    pub(crate) source: &'a str,
    /// Where it lands, absolute.
    pub(crate) destination: String,
    pub(crate) owner: &'a str,
    pub(crate) group: &'static str,
    pub(crate) directories: Vec<Directory>,
    /// For a sealed source, the destination as the tree states it, which its copy's associated
    /// data names.
    pub(crate) sealed: Option<String>,
}

impl Placement<'_> {
    /// Returns the associated data of the copy of a sealed source: the source, then the destination
    /// as the tree states it.
    pub(crate) fn associated_data(&self) -> Option<[&str; 2]> {
        self.sealed
            .as_deref()
            .map(|destination| [self.source, destination])
    }

    /// Returns the file, holding `copy` when its source is sealed.
    pub(crate) fn file(self, copy: impl FnOnce(&str) -> Result<Sealed>) -> Result<File> {
        let content = match self.associated_data() {
            Some(data) => Content::Sealed {
                copy: SealedCopy {
                    copy: copy(self.source)?,
                    associated_data: data.map(str::to_owned).to_vec(),
                },
                mode: SEALED.to_owned(),
            },
            None => Content::Source(self.source.to_owned()),
        };
        Ok(File {
            destination: self.destination,
            owner: self.owner.to_owned(),
            group: self.group.to_owned(),
            directories: self.directories,
            content,
        })
    }
}

/// Returns every file `declared` places on `host` from its selections, in placement order: a home
/// placement once per carrying user, an absolute one once, and one source per destination.
pub(crate) fn placements<'a>(
    host: &Name,
    declared: &'a Declared,
    selections: &'a Selections,
) -> Result<Vec<Placement<'a>>> {
    let mut placements = Vec::new();
    for selected in declared.selected() {
        let carried = !selected.carriers.is_empty();
        let selection = &selections[&(selected.root, selected.name.clone())];
        for placed in &selection.files {
            if !tree::places(selected.root, placed.destination.tree(), carried) {
                continue;
            }
            let sealed = placed.sealed.then(|| placed.destination.to_string());
            placements.extend(place(
                &placed.source,
                &placed.destination,
                selected.carriers,
                sealed,
            ));
        }
    }
    let mut taken = BTreeMap::new();
    for placement in &placements {
        if let Some(other) = taken.insert(placement.destination.as_str(), placement.source) {
            return Err(Error::declared(format!(
                "host `{host}`: expected one source for `{}`, found `{other}` and `{}`",
                placement.destination, placement.source
            )));
        }
    }
    Ok(placements)
}

/// Resolves one placement onto the host: a home destination once per carrier, owned by that user,
/// and an absolute destination once, owned by root.
fn place<'a>(
    source: &'a str,
    destination: &Destination,
    carriers: &'a [UserName],
    sealed: Option<String>,
) -> Vec<Placement<'a>> {
    match destination {
        Destination::Home(below) => carriers
            .iter()
            .map(|user| {
                let home = home(user);
                Placement {
                    source,
                    destination: format!("{home}/{below}"),
                    owner: user.as_str(),
                    group: USERS,
                    directories: directories(&home, ancestors(below), OWNED),
                    sealed: sealed.clone(),
                }
            })
            .collect(),
        Destination::Absolute(below) => vec![Placement {
            source,
            destination: format!("/{below}"),
            owner: ROOT,
            group: ROOT,
            directories: directories("", ancestors(below).skip(1), SYSTEM),
            sealed,
        }],
    }
}

/// Returns a user's home.
fn home(user: &UserName) -> String {
    format!("/home/{user}")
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
