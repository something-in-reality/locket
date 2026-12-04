//! [`StorePath`], a path in the nix store.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::daemon::Daemon;
use crate::digest::Digest;
use crate::error::{Error, Result};
use crate::path_info::PathInfo;

/// The longest name a store path carries.
const MAX_NAME: usize = 211;

/// The characters a store path name holds beyond ASCII letters and digits.
const PUNCTUATION: [char; 6] = ['+', '-', '.', '_', '?', '='];

/// A path in the store, `/nix/store/<digest>-<name>`, its 20-byte digest in nix's base32.
///
/// `Display`, `FromStr` and serde use the absolute path, as nix prints it. Paths order as their
/// text does.
///
/// # Examples
///
/// ```
/// use std::path::PathBuf;
///
/// use nix::StorePath;
///
/// let path: StorePath = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello-2.12".parse()?;
/// assert_eq!(
///     PathBuf::from(&path).file_name().and_then(|name| name.to_str()),
///     Some("7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello-2.12")
/// );
/// # Ok::<(), nix::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct StorePath {
    digest: Digest,
    name: String,
}

impl StorePath {
    /// The directory the store is mounted at.
    pub const DIR: &str = "/nix/store";

    /// Parses `<digest>-<name>`, the path below the store's directory.
    fn from_base_name(text: &str) -> Result<Self> {
        let expected = "a store path's base name, `<digest>-<name>`";
        let (digest, name) = text
            .split_at_checked(32)
            .and_then(|(digest, rest)| Some((digest, rest.strip_prefix('-')?)))
            .ok_or_else(|| Error::value(expected, text))?;
        let named = !name.is_empty()
            && name.len() <= MAX_NAME
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || PUNCTUATION.contains(&c));
        if !named {
            return Err(Error::value(expected, text));
        }
        Ok(StorePath {
            digest: digest.parse()?,
            name: name.to_owned(),
        })
    }

    /// Returns the [`PathInfo`] of each path in this path's closure, each after its references.
    ///
    /// The order is a function of the closure: unrelated paths order as their text does.
    ///
    /// # Errors
    ///
    /// The errors of every [`Daemon`] operation, and [`Error::Absent`] if the store lacks a path
    /// of the closure.
    pub async fn closure(&self, daemon: &mut Daemon) -> Result<Vec<PathInfo>> {
        let mut path_infos = BTreeMap::new();
        let mut unread = vec![self.clone()];
        while let Some(store_path) = unread.pop() {
            if path_infos.contains_key(&store_path) {
                continue;
            }
            let path_info =
                daemon
                    .query_path_info(&store_path)
                    .await?
                    .ok_or_else(|| Error::Absent {
                        store_path: store_path.clone(),
                    })?;
            unread.extend(
                path_info
                    .references
                    .iter()
                    .filter(|reference| !path_infos.contains_key(*reference))
                    .cloned(),
            );
            path_infos.insert(store_path, path_info);
        }
        let mut ordered = Vec::with_capacity(path_infos.len());
        let mut placed = BTreeSet::new();
        for store_path in path_infos.keys() {
            place(store_path, &path_infos, &mut placed, &mut ordered);
        }
        Ok(ordered)
    }

    /// Returns the path's digest, as `j44ff051…`: 32 characters of nix's base32.
    #[must_use]
    pub fn digest(&self) -> String {
        self.digest.to_string()
    }

    /// Returns the path's short form, as `nixos-system-dev-26.11 (j44ff051)`.
    #[must_use]
    pub fn short(&self) -> Short<'_> {
        Short(self)
    }
}

/// A store path written as its name and the first eight characters of its digest.
///
/// Created by [`StorePath::short`].
#[derive(Debug, Clone, Copy)]
pub struct Short<'a>(&'a StorePath);

impl fmt::Display for Short<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digest = self.0.digest.to_string();
        let prefix = digest.get(..8).unwrap_or(&digest);
        write!(f, "{} ({prefix})", self.0.name)
    }
}

/// Appends `store_path`'s info to `ordered` after its references', each once.
fn place(
    store_path: &StorePath,
    path_infos: &BTreeMap<StorePath, PathInfo>,
    placed: &mut BTreeSet<StorePath>,
    ordered: &mut Vec<PathInfo>,
) {
    if !placed.insert(store_path.clone()) {
        return;
    }
    let path_info = &path_infos[store_path];
    for reference in &path_info.references {
        place(reference, path_infos, placed, ordered);
    }
    ordered.push(path_info.clone());
}

impl FromStr for StorePath {
    type Err = Error;

    /// Parses `/nix/store/<digest>-<name>`.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is not a store path.
    fn from_str(text: &str) -> Result<Self> {
        text.strip_prefix(StorePath::DIR)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|base| !base.contains('/'))
            .ok_or_else(|| Error::value("a store path, `/nix/store/<digest>-<name>`", text))
            .and_then(StorePath::from_base_name)
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}-{}", StorePath::DIR, self.digest, self.name)
    }
}

impl From<&StorePath> for PathBuf {
    fn from(path: &StorePath) -> Self {
        PathBuf::from(path.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A store path is the store directory, a digest of nix's base-32 and a name; a path outside
    // the store directory, below a store path, of another alphabet, or without a name is refused.
    #[test]
    fn store_path_is_the_store_dir_a_digest_and_a_name() {
        let text = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello-2.12";
        let path: StorePath = text.parse().expect("a store path");
        assert_eq!(path.to_string(), text);
        assert_eq!(path.digest.to_string(), "7dcp118s2w5k5h55n3a8w8vyxyj1yyli");
        assert_eq!(path.short().to_string(), "hello-2.12 (7dcp118s)");
        for wrong in [
            "7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello/bin",
            "/nix/store/edcp118s2w5k5h55n3a8w8vyxyj1yyli-hello",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-.hidden",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-a b",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli",
        ] {
            let parsed = wrong.parse::<StorePath>();
            assert!(
                matches!(parsed, Err(Error::Value { .. })),
                "{wrong}: {parsed:?}"
            );
        }
    }
}
