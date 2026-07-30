//! The disk layout, declared once: `image/` assembles the disk from it, palm
//! renders it into the lock, and the module that mounts `/pool` and grows it
//! on first boot reads it from there — neither side owns it, so neither can
//! drift. This is the one place a second copy means a host that does not
//! boot.
//!
//! Sections speak systemd-repart's vocabulary and serialize under repart's
//! own key spellings, so what lands in the lock is repart.d sections either
//! side feeds through without translation.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The ESP's GPT label.
pub const ESP: &str = "esp";
/// The pool's GPT label — the one partition that holds state.
pub const POOL: &str = "pool";

/// The whole disk: `[Partition]` sections keyed by definition name. repart
/// reads definitions in file-name order and matches them against what the
/// disk already carries in that same order; a `BTreeMap` holds exactly that
/// order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub partitions: BTreeMap<String, Partition>,
}

/// One repart.d `[Partition]` section.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Partition {
    /// repart's partition type: `esp`, `linux-generic`.
    pub r#type: String,
    /// The filesystem repart formats: `vfat`, `ext4`.
    pub format: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_min_bytes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_max_bytes: Option<String>,
    /// Directories formatted into the filesystem — repart's space-separated
    /// `MakeDirectories=` value.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        with = "space_separated"
    )]
    pub make_directories: Vec<String>,
}

impl Layout {
    /// The layout. The ESP is fixed at 1 GiB — generations land in it from
    /// the first converge onward — and pool comes last and unbounded, so it
    /// is the one repart grows into whatever disk the machine turns out to
    /// have.
    pub fn declared() -> Self {
        let esp = Partition {
            r#type: "esp".into(),
            format: "vfat".into(),
            label: ESP.into(),
            size_min_bytes: Some("1G".into()),
            size_max_bytes: Some("1G".into()),
            make_directories: Vec::new(),
        };
        let pool = Partition {
            r#type: "linux-generic".into(),
            format: "ext4".into(),
            label: POOL.into(),
            size_min_bytes: None,
            size_max_bytes: None,
            // The bind sources: stage 1 mounts over these before anything
            // could create them, and a pool repart has just formatted holds
            // nothing at all.
            make_directories: vec!["/nix/var".into(), "/persist".into()],
        };
        let layout = Layout {
            partitions: BTreeMap::from([("10-esp".into(), esp), ("20-pool".into(), pool)]),
        };
        assert!(
            layout.pool_states_directories(),
            "a declared pool states the directories it is formatted with"
        );
        layout
    }

    /// The section labelled `label`, when the layout carries one.
    pub fn partition(&self, label: &str) -> Option<&Partition> {
        self.partitions.values().find(|p| p.label == label)
    }

    /// Whether a declared pool states the directories it is formatted with.
    /// `MakeDirectories` serializes only when it holds something, so a pool
    /// stating none reaches the module that mounts it as an absent key — and an
    /// absent key there splits into one empty directory name, which is a pool
    /// with neither bind source and a machine that gets as far as stage 1. The
    /// authoring side above holds the invariant; a layout with no pool at all
    /// states none and needs none.
    fn pool_states_directories(&self) -> bool {
        self.partition(POOL)
            .is_none_or(|pool| !pool.make_directories.is_empty())
    }
}

mod space_separated {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(dirs: &[String], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&dirs.join(" "))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
        Ok(String::deserialize(d)?
            .split_whitespace()
            .map(str::to_owned)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The serialized shape is the agreement: repart's key spellings, the
    /// definition names carrying the order, `MakeDirectories` as repart's
    /// space-separated value. A reader of the lock feeds these sections
    /// through as they are.
    #[test]
    fn the_declared_layout_serializes_as_repart_sections() {
        assert_eq!(
            serde_json::to_value(Layout::declared()).unwrap(),
            json!({
                "partitions": {
                    "10-esp": {
                        "Type": "esp",
                        "Format": "vfat",
                        "Label": "esp",
                        "SizeMinBytes": "1G",
                        "SizeMaxBytes": "1G",
                    },
                    "20-pool": {
                        "Type": "linux-generic",
                        "Format": "ext4",
                        "Label": "pool",
                        "MakeDirectories": "/nix/var /persist",
                    },
                }
            })
        );
    }

    #[test]
    fn the_layout_survives_the_lock() {
        let rendered = serde_json::to_string(&Layout::declared()).unwrap();
        let read: Layout = serde_json::from_str(&rendered).unwrap();
        assert_eq!(read, Layout::declared());
    }

    /// A pool that states no directories is a pool whose `MakeDirectories`
    /// vanishes from the lock rather than emptying — and absence is what the
    /// mounting module turns into a single empty name. The declared layout
    /// carries the invariant; this is why it has to.
    #[test]
    fn a_declared_pool_states_the_directories_it_is_formatted_with() {
        assert!(Layout::declared().pool_states_directories());

        let mut empty = Layout::declared();
        empty
            .partitions
            .values_mut()
            .filter(|p| p.label == POOL)
            .for_each(|pool| pool.make_directories.clear());
        assert!(!empty.pool_states_directories());
        assert_eq!(
            serde_json::to_value(&empty).unwrap()["partitions"]["20-pool"]["MakeDirectories"],
            json!(null),
            "an empty value is an absent key, not an empty one"
        );
    }

    #[test]
    fn both_partitions_answer_by_label() {
        let layout = Layout::declared();
        assert_eq!(
            layout.partition(ESP).unwrap().size_max_bytes.as_deref(),
            Some("1G")
        );
        assert_eq!(
            layout.partition(POOL).unwrap().make_directories,
            ["/nix/var", "/persist"]
        );
        assert!(layout.partition("swap").is_none());
    }
}
