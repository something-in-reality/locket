//! Sealed files: the `.secret` intakes a cluster places, and the hosts they
//! are for. The audience is derived from placement — where a file sits in a
//! tree decides which hosts receive it — so it is read off the walk here and
//! nowhere else.

use std::collections::{BTreeMap, BTreeSet};

use identity::Name;
use serde::{Deserialize, Serialize};

use crate::Hash;
use crate::host::Host;
use crate::selection::Selections;
use crate::tree::Root;

/// The suffix that marks a sealed file. It marks the file, never its
/// destination, so it comes off the placed path.
pub const SECRET: &str = "secret";

/// One sealed file in the tree, and who it is for. `audience` is derived — the
/// hosts whose selections place the file — and `sealed` is the per-host hash
/// of the rewrapped blob under `clusters/<c>/secrets/`, which the parse holds
/// to the audience exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    pub src: String,
    pub audience: Vec<Name>,
    pub sealed: BTreeMap<Name, Hash>,
}

/// Whether a selection's placement lands on a host: a `~` placement outside
/// `users/` needs a user to carry it, and everything else lands wherever the
/// selection is selected. The one rule, read by the lock's own audience and by
/// the cluster-wide reading a seal is written against.
pub(crate) fn places(root: Root, path: &str, users: bool) -> bool {
    root == Root::Users || users || !path.starts_with('~')
}

/// Every sealed file the cluster places, with the hosts that carry it and the
/// blobs `rewrap` sealed for them — the audience derived from the walk, so a
/// placement change moves it and a lock that no longer matches its seals is a
/// refusal at the next build.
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

/// The sealed files one host carries: the placements of its selections that
/// land on it.
fn sealed<'a>(host: &'a Host, selections: &'a Selections) -> impl Iterator<Item = &'a str> {
    // A `~` placement outside `users/` belongs to a principal, and every user
    // a host declares is one: `root` is refused at the parse.
    let users = !host.users.is_empty();
    host.selected()
        .filter_map(|(root, name)| Some((root, selections.get(&root)?.get(name.as_str())?)))
        .flat_map(move |(root, walked)| {
            walked
                .files
                .iter()
                .filter(move |file| file.secret && places(root, &file.path, users))
                .map(|file| file.src.as_str())
        })
}
