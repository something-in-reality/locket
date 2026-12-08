//! Closures: every path a set of paths refers to, directly or through others.

use std::collections::{BTreeMap, BTreeSet};

use futures::io::{AsyncRead, AsyncWrite};

use crate::daemon::Daemon;
use crate::error::{Error, Result};
use crate::path_info::PathInfo;

/// Returns what the store records of each path of the closure of `roots`, in [`order`].
///
/// # Errors
///
/// The errors of every [`Daemon`] operation, and [`Error::Absent`] where the store lacks a path
/// of the closure.
pub async fn query<R, W>(
    daemon: &mut Daemon<R, W>,
    roots: impl IntoIterator<Item = impl Into<String>>,
) -> Result<Vec<PathInfo>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut infos = BTreeMap::new();
    let mut unread: Vec<String> = roots.into_iter().map(Into::into).collect();
    while let Some(path) = unread.pop() {
        if infos.contains_key(&path) {
            continue;
        }
        let info = daemon
            .query_path_info(&path)
            .await?
            .ok_or_else(|| Error::Absent(path.clone()))?;
        let references = info
            .references
            .iter()
            .filter(|reference| !infos.contains_key(*reference));
        unread.extend(references.cloned());
        infos.insert(path, info);
    }
    Ok(order(infos))
}

/// Returns the paths of a closure, `infos` by path, each after the paths it refers to: the order
/// the store adds them in.
///
/// The order is a function of the closure: paths that do not refer to each other order as their
/// text does. A reference outside `infos` is passed over.
pub fn order(infos: BTreeMap<String, PathInfo>) -> Vec<PathInfo> {
    let mut placed = BTreeSet::new();
    let mut ordered = Vec::with_capacity(infos.len());
    for path in infos.keys() {
        place(path, &infos, &mut placed, &mut ordered);
    }
    ordered
}

/// Appends the info of `path` to `ordered` after its references', each once.
fn place<'a>(
    path: &'a str,
    infos: &'a BTreeMap<String, PathInfo>,
    placed: &mut BTreeSet<&'a str>,
    ordered: &mut Vec<PathInfo>,
) {
    let Some(info) = infos.get(path) else {
        return;
    };
    if !placed.insert(path) {
        return;
    }
    for reference in info
        .references
        .iter()
        .filter(|reference| *reference != path)
    {
        place(reference, infos, placed, ordered);
    }
    ordered.push(info.clone());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the info of `path`, which refers to `references`.
    fn info(path: &str, references: &[&str]) -> (String, PathInfo) {
        let info = PathInfo {
            path: path.to_owned(),
            deriver: None,
            nar_hash: [0; 32],
            nar_size: 8,
            references: references
                .iter()
                .map(|reference| (*reference).to_owned())
                .collect(),
            content_address: None,
        };
        (path.to_owned(), info)
    }

    // Each path follows the paths it refers to, a self-reference aside; unrelated paths follow the
    // order of their text.
    #[test]
    fn references_come_first() {
        let infos = BTreeMap::from([
            info(
                "/nix/store/a-app",
                &["/nix/store/z-lib", "/nix/store/a-app"],
            ),
            info("/nix/store/m-tool", &[]),
            info("/nix/store/z-lib", &["/nix/store/y-libc"]),
            info("/nix/store/y-libc", &[]),
        ]);
        let ordered: Vec<String> = order(infos).into_iter().map(|info| info.path).collect();
        assert_eq!(
            ordered,
            [
                "/nix/store/y-libc",
                "/nix/store/z-lib",
                "/nix/store/a-app",
                "/nix/store/m-tool"
            ]
        );
    }
}
