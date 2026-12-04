//! [`Layout`]: what a NixOS system mounts and what it keeps across boots, as its toplevel's
//! `configuration.json` states them, which the host's switch and `locket diff` read; the file's
//! other keys are left.
//!
//! A system whose [`Layout::reboots`] holds against the one before is activated at the next boot
//! rather than in place: `switch-to-configuration` stops a filesystem the new system drops or
//! changes, and one in use, as `/var` and `/home` are, does not stop. A system that keeps paths
//! ([`Persistence`]) refuses a switch while its persistent root holds an entry no kept path
//! holds ([`Persistence::keeps`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The entries of `<root>/var` that are no state: caches, temporary files, locks and runtime
/// links, which no check reads.
pub(crate) const VOLATILE: [&str; 5] = ["cache", "tmp", "lock", "run", "empty"];

/// What a system mounts, by mount point, and what it keeps, when it keeps paths on a persistent
/// root; a system composed before either was stated has neither.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Layout {
    /// Each filesystem of the system's fstab, by its mount point.
    #[serde(default)]
    pub mounts: BTreeMap<String, Mount>,
    /// What the system keeps across boots of a root that starts empty.
    #[serde(default)]
    pub persistence: Option<Persistence>,
}

/// A mount: what is mounted, its type, and its options, comma-separated.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Mount {
    /// The device or the directory mounted.
    pub what: String,
    /// The filesystem's type, `none` for a bind.
    #[serde(rename = "type")]
    pub kind: String,
    /// The mount's options.
    pub options: String,
}

/// What a system keeps: its persistent root, which holds each kept path at the same path below
/// it, and each kept path, absolute.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Persistence {
    /// The persistent root, `/pool`.
    pub root: PathBuf,
    /// Each path the system keeps, absolute: a directory or a file.
    pub kept: Vec<PathBuf>,
}

impl Layout {
    /// Returns whether the system of `self`, running, reaches the system of `to` only by a
    /// reboot: `to` drops or changes a mount of `self`. A system that states no mounts, as one
    /// composed before they were stated, is taken to change none.
    #[must_use]
    pub fn reboots(&self, to: &Layout) -> bool {
        !to.mounts.is_empty()
            && (self.mounts.iter()).any(|(at, mount)| to.mounts.get(at) != Some(mount))
    }
}

impl Persistence {
    /// Returns whether `path`, absolute, is kept, or holds a kept path, so a check leaves it.
    #[must_use]
    pub fn keeps(&self, path: &Path) -> bool {
        (self.kept.iter()).any(|kept| kept.starts_with(path) || path.starts_with(kept))
    }

    /// Returns each of `entries`, absolute, that no kept path is or holds.
    #[must_use]
    pub fn unkept(&self, entries: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
        let mut unkept: Vec<PathBuf> = (entries.into_iter())
            .filter(|entry| !self.keeps(entry))
            .collect();
        unkept.sort();
        unkept
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn layout(value: serde_json::Value) -> Layout {
        serde_json::from_value(value).expect("a layout")
    }

    fn mount(what: &str) -> serde_json::Value {
        json!({ "what": what, "type": "none", "options": "bind" })
    }

    // A system reboots into another that drops or changes a mount, and not into one that adds
    // a mount alone; a system that states no mounts reboots nothing.
    #[test]
    fn a_dropped_or_changed_mount_reboots() {
        let before = layout(json!({ "mounts": { "/var": mount("/pool/var"),
                                                "/nix": mount("/pool/nix") } }));
        let added = layout(json!({ "mounts": { "/var": mount("/pool/var"),
                                               "/nix": mount("/pool/nix"),
                                               "/var/lib/a": mount("/pool/var/lib/a") } }));
        let dropped = layout(json!({ "mounts": { "/nix": mount("/pool/nix") } }));
        let changed = layout(json!({ "mounts": { "/var": mount("/pool/other"),
                                                 "/nix": mount("/pool/nix") } }));
        assert!(!before.reboots(&before));
        assert!(!before.reboots(&added));
        assert!(before.reboots(&dropped));
        assert!(before.reboots(&changed));
        assert!(!Layout::default().reboots(&dropped));
        assert!(!before.reboots(&Layout::default()));
    }

    // An entry is kept when a kept path is it, holds it or lies below it; every other entry is
    // unkept, sorted.
    #[test]
    fn an_entry_no_kept_path_holds_is_unkept() {
        let persistence = Persistence {
            root: PathBuf::from("/pool"),
            kept: [
                "/var/lib/nixos",
                "/home/dyl/.config/locket",
                "/home/dyl/code",
            ]
            .map(PathBuf::from)
            .to_vec(),
        };
        let entries = [
            "/var/lib/nixos",
            "/var/lib/stalwart",
            "/home/dyl/.config",
            "/home/dyl/code",
            "/home/dyl/.cache",
            "/var/lib/nixos/uid-map",
            "/var/lib/nix",
        ]
        .map(PathBuf::from);
        assert_eq!(
            persistence.unkept(entries),
            ["/home/dyl/.cache", "/var/lib/nix", "/var/lib/stalwart"].map(PathBuf::from)
        );
    }
}
