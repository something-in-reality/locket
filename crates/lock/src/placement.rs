//! What a host places: each file its selections' trees place, resolved onto the host. A `~`
//! expands onto every user that carries it, ownership and the directories on the way follow from
//! tree position, a sealed source is the copy sealed for the host, with the associated data that
//! opens it, and a plain file in the home the directory was locked from links into that
//! directory.

use std::collections::BTreeMap;

use identity::{Name, Sealed};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::host::{Declared, ROOT, UserName};
use crate::resolution::Home;
use crate::tree::{self, Destination, Selections};

/// The mode a directory below a user's home is created with.
const OWNED: &str = "0700";

/// The mode a directory on the way to an absolute path is created with.
const SYSTEM: &str = "0755";

/// The group a user's files belong to.
const USERS: &str = "users";

/// A file a host places: where it lands, its owner and group, the directories created on the way,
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

/// What a placed file holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    /// A file of the infra directory, by its infra-relative path, linked to its store copy.
    Source(String),
    /// A file of the infra directory, linked to it where it sits in the home the directory was
    /// locked from: the absolute path of the link's target.
    Link(String),
    /// The copy of a sealed source sealed for the host, which the host opens.
    Copy(SealedCopy),
}

/// A copy sealed for one host, and the associated data that opens it under the host's seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct SealedCopy {
    /// The sealed bytes.
    pub sealed: Sealed,
    /// The associated data: the source, then the destination.
    pub associated_data: [String; 2],
}

/// What a copy seals for a host: the secret of the intake at a source, or the cluster seed's key
/// for a purpose.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Plaintext<'a> {
    /// The intake at this infra-relative source.
    Intake(&'a str),
    /// The cluster seed's key for this purpose.
    Key(&'a str),
}

impl Plaintext<'_> {
    /// Returns the name the copy is kept under below its host's directory: the intake's source,
    /// or the purpose.
    pub(crate) fn source(&self) -> &str {
        match self {
            Plaintext::Intake(source) | Plaintext::Key(source) => source,
        }
    }
}

/// Returns every file `declared` places on `host` from its selections, in placement order: a home
/// placement once per carrying user, an absolute one once, and one source per destination.
///
/// A sealed source holds the copy `copy` returns for it, given the source and the associated data
/// the copy is sealed with: the source, then the destination as the tree states it. A plain file
/// placed in the home of `live`'s user links into the directory `live` names.
pub(crate) fn files(
    host: &Name,
    declared: &Declared,
    selections: &Selections,
    live: Option<&Home>,
    copy: &mut impl FnMut(Plaintext<'_>, [&str; 2]) -> Result<SealedCopy>,
) -> Result<Vec<File>> {
    let mut files = Vec::new();
    let mut sources = BTreeMap::new();
    for selected in declared.selected() {
        let carried = !selected.carriers.is_empty();
        let selection = &selections[(selected.root, selected.name)];
        for placed in &selection.files {
            if !tree::places(selected.root, placed.destination.tree(), carried) {
                continue;
            }
            let content = if placed.sealed {
                let destination = placed.destination.to_string();
                let plaintext = Plaintext::Intake(&placed.source);
                Content::Copy(copy(plaintext, [&placed.source, &destination])?)
            } else {
                Content::Source(placed.source.clone())
            };
            for file in place(&placed.destination, selected.carriers, live, content) {
                let source = placed.source.as_str();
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

/// Resolves one placement onto the host, holding `content`: a home destination once per carrier,
/// owned by that user, and an absolute destination once, owned by root. A source in the home of
/// `live`'s user is a link into the directory `live` names.
fn place(
    destination: &Destination,
    carriers: &[UserName],
    live: Option<&Home>,
    content: Content,
) -> Vec<File> {
    match destination {
        Destination::Home(below) => carriers
            .iter()
            .map(|user| {
                let home = home(user);
                let content = match (&content, live) {
                    (Content::Source(source), Some(live)) if live.user() == user => {
                        Content::Link(format!("{home}/{}/{source}", live.path()))
                    }
                    _ => content.clone(),
                };
                File {
                    destination: format!("{home}/{below}"),
                    owner: user.as_str().to_owned(),
                    group: USERS.to_owned(),
                    directories: directories(&home, ancestors(below), OWNED),
                    content,
                }
            })
            .collect(),
        // The top-level directory, such as `/etc` or `/var`, is the system's own, so the
        // directories created start below it.
        Destination::Absolute(below) => vec![File {
            destination: format!("/{below}"),
            owner: ROOT.to_owned(),
            group: ROOT.to_owned(),
            directories: directories("", ancestors(below).skip(1), SYSTEM),
            content,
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
