//! The disk layout, declared once: disk assembly writes the partitions from
//! it, and the module that mounts `/pool` and grows it on first boot reads
//! the same declaration. Neither side owns it, so neither can drift. This is
//! the one place a second copy means a host that does not boot.
//!
//! [`Layout::declared`] is that declaration, `protocol/layout.json` is what it
//! renders, and `build/nix/generic.nix` reads that document from the belmont
//! the composition evaluates, so the layout nix sees is the pinned revision's
//! own.
//!
//! Sections serialize under systemd-repart's own key spellings, so what lands
//! in the lock is repart.d sections either side feeds through without
//! translation.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// A partition's GPT label: the ESP the firmware reads, and the pool, which is
/// the one partition that holds state.
///
/// Both sides address a section by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Label {
    /// The EFI system partition the firmware reads.
    Esp,
    /// The partition that holds state.
    Pool,
}

/// The filesystem repart formats a partition with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// FAT32, the filesystem the firmware reads an ESP as.
    Vfat,
    /// ext4, the filesystem the pool carries.
    Ext4,
}

impl Label {
    /// Returns the label as repart writes it and the GPT entry names it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Label::Esp => "esp",
            Label::Pool => "pool",
        }
    }
}

impl Format {
    /// Returns the filesystem as repart and mkfs name it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Format::Vfat => "vfat",
            Format::Ext4 => "ext4",
        }
    }
}

impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The whole disk: `[Partition]` sections keyed by definition name.
///
/// repart reads definitions in file-name order and matches them against what
/// the disk already carries in that same order; a `BTreeMap` holds exactly that
/// order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    /// The sections, keyed by repart definition name.
    pub partitions: BTreeMap<String, Partition>,
}

/// One repart.d `[Partition]` section.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Partition {
    /// repart's partition type: `esp`, `linux-generic`.
    pub r#type: String,
    /// The filesystem repart formats the partition with.
    pub format: Format,
    /// The GPT label both sides address the section by.
    pub label: Label,
    /// repart's `SizeMinBytes=`: the floor the partition is grown to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_min_bytes: Option<String>,
    /// repart's `SizeMaxBytes=`: the ceiling the partition is capped at.
    ///
    /// An absent ceiling is the partition repart grows into the rest of the
    /// disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_max_bytes: Option<String>,
    /// Directories formatted into the filesystem: repart's space-separated
    /// `MakeDirectories=` value.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        with = "space_separated"
    )]
    pub make_directories: Vec<String>,
}

impl Layout {
    /// Returns the declared layout.
    ///
    /// The ESP is fixed at 1 GiB, because generations land in it from the
    /// first converge onward. Pool comes last and unbounded, so it is the one
    /// repart grows into whatever disk the machine turns out to have.
    ///
    /// # Examples
    ///
    /// ```
    /// use protocol::{Label, Layout};
    ///
    /// let layout = Layout::declared();
    /// let pool = layout.partition(Label::Pool).unwrap();
    /// assert_eq!(pool.size_max_bytes, None);
    /// ```
    #[must_use]
    pub fn declared() -> Self {
        let esp = Partition {
            r#type: "esp".into(),
            format: Format::Vfat,
            label: Label::Esp,
            size_min_bytes: Some("1G".into()),
            size_max_bytes: Some("1G".into()),
            make_directories: Vec::new(),
        };
        let pool = Partition {
            r#type: "linux-generic".into(),
            format: Format::Ext4,
            label: Label::Pool,
            size_min_bytes: None,
            size_max_bytes: None,
            // The bind sources: stage 1 mounts over these before anything
            // could create them, and a pool repart has just formatted holds
            // nothing at all.
            make_directories: vec!["/nix/var".into(), "/persist".into()],
        };
        Layout {
            partitions: BTreeMap::from([("10-esp".into(), esp), ("20-pool".into(), pool)]),
        }
    }

    /// Returns the section labelled `label`, when the layout carries one.
    #[must_use]
    pub fn partition(&self, label: Label) -> Option<&Partition> {
        self.partitions.values().find(|p| p.label == label)
    }

    /// Returns whether a declared pool states the directories it is formatted
    /// with.
    ///
    /// `MakeDirectories` serializes only when it holds something, so a pool
    /// stating none reaches the module that mounts it as an absent key. An
    /// absent key there splits into one empty directory name, which is a pool
    /// with neither bind source and a machine that gets as far as stage 1. A
    /// layout with no pool at all states none and needs none.
    #[cfg(test)]
    fn pool_states_directories(&self) -> bool {
        self.partition(Label::Pool)
            .is_none_or(|pool| !pool.make_directories.is_empty())
    }
}

mod space_separated {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(dirs: &[String], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&dirs.join(" "))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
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

    // The serialized shape is the agreement: repart's key spellings, the
    // definition names carrying the order, `MakeDirectories` as repart's
    // space-separated value. A reader of the lock feeds these sections through
    // as they are.
    #[test]
    fn declared_layout_serializes_as_repart_sections() {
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

    // `layout.json` is what nix reads, this type is what disk assembly reads,
    // and the committed document is what the type renders. A field added or
    // renamed fails here until the document is re-rendered.
    #[test]
    fn committed_document_is_what_the_type_renders() {
        assert_eq!(
            include_str!("../layout.json"),
            serde_json::to_string_pretty(&Layout::declared()).expect("rendering the layout") + "\n"
        );
    }

    #[test]
    fn layout_survives_the_lock() {
        let rendered = serde_json::to_string(&Layout::declared()).unwrap();
        let read: Layout = serde_json::from_str(&rendered).unwrap();
        assert_eq!(read, Layout::declared());
    }

    // A pool that states no directories loses its `MakeDirectories` from the
    // lock rather than emptying it, and the mounting module turns that absence
    // into a single empty name. The declared layout carries the invariant.
    #[test]
    fn declared_pool_states_the_directories_it_is_formatted_with() {
        assert!(Layout::declared().pool_states_directories());

        let mut empty = Layout::declared();
        empty
            .partitions
            .values_mut()
            .filter(|p| p.label == Label::Pool)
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
            layout
                .partition(Label::Esp)
                .unwrap()
                .size_max_bytes
                .as_deref(),
            Some("1G")
        );
        assert_eq!(
            layout.partition(Label::Pool).unwrap().make_directories,
            ["/nix/var", "/persist"]
        );
    }
}
