//! Sealed files: the `.secret` intakes a cluster places, and the hosts they
//! are for. The audience is derived from placement, because where a file sits
//! in a tree decides which hosts receive it, so it is read off the walk here
//! and nowhere else.

use std::collections::{BTreeMap, BTreeSet};

use identity::Name;
use serde::{Deserialize, Serialize};

use crate::host::{Host, Selects};
use crate::selection::Selections;
use crate::tree::{Root, Tree};
use protocol::Hash;

/// The suffix that marks a sealed file.
///
/// It marks the file, never its destination, so it comes off the placed path.
pub const SECRET: &str = "secret";

/// One sealed file in the tree, and who it is for.
///
/// `audience` is derived: the hosts whose selections place the file. `sealed`
/// is the per-host hash of the rewrapped blob under `clusters/<c>/secrets/`,
/// which the parse holds to the audience exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    /// The intake file's path, relative to the data repo.
    pub src: String,
    /// The hosts the file is placed on, derived from the walk.
    pub audience: Vec<Name>,
    /// The rewrapped blob's content address, per host of the audience.
    pub sealed: BTreeMap<Name, Hash>,
}

/// Returns whether a selection's placement lands on a host.
///
/// A `home/` placement outside `users/` needs a user to carry it, and a
/// `root/` placement lands wherever the selection is selected. The one rule,
/// read by the lock's own audience and by the cluster-wide reading a seal is
/// written against.
pub(crate) fn places(root: Root, tree: Tree, users: bool) -> bool {
    root == Root::Users || users || tree == Tree::Root
}

/// Returns every sealed file the cluster places, with the hosts that carry it
/// and the blobs `rewrap` sealed for them.
///
/// The audience is derived from the walk, so a placement change moves it and a
/// lock that no longer matches its seals is a refusal at the next build.
pub(crate) fn carried(
    hosts: &BTreeMap<Name, Host>,
    selections: &Selections,
    rewrapped: &BTreeMap<String, BTreeMap<Name, Hash>>,
) -> Vec<Secret> {
    hosts
        .iter()
        .flat_map(|(name, host)| sealed(host, selections).map(move |src| (src, name)))
        .fold(
            BTreeMap::<&str, BTreeSet<Name>>::new(),
            |mut carried, (src, host)| {
                carried.entry(src).or_default().insert(host.clone());
                carried
            },
        )
        .into_iter()
        .map(|(src, audience)| Secret {
            sealed: rewrapped.get(src).cloned().unwrap_or_default(),
            src: src.to_string(),
            audience: audience.into_iter().collect(),
        })
        .collect()
}

/// Returns the sealed files one host carries: the placements of its selections
/// that land on it.
fn sealed<'a>(host: &'a Host, selections: &'a Selections) -> impl Iterator<Item = &'a str> {
    host.selected()
        .filter_map(|selected| {
            let walked = selections
                .get(&selected.root)?
                .get(selected.name.as_str())?;
            Some((selected.root, !selected.carriers.is_empty(), walked))
        })
        .flat_map(|(root, carried, walked)| {
            walked
                .files
                .iter()
                .filter(move |file| file.secret && places(root, file.destination.tree(), carried))
                .map(|file| file.src.as_str())
        })
}
