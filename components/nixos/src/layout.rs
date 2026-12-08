//! [`Layout`]: what a NixOS system boots and mounts, as its toplevel's `configuration.json` states
//! them.
//!
//! A system whose layout [`reboots`](Layout::reboots) against the running one's is booted into:
//! `switch-to-configuration` loads no kernel or initrd, and a filesystem in use that the new system
//! drops or changes does not stop.

use std::collections::BTreeMap;

use nix_store::{Error, Result};
use serde::Deserialize;

/// The file of a system's toplevel that states its layout.
pub const FILE: &str = "configuration.json";

/// What a system boots, and what it mounts by mount point; each is empty where `configuration.json`
/// does not state it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Layout {
    /// What the system boots.
    #[serde(default)]
    pub boot: Option<Boot>,
    /// Each filesystem of the system's fstab, by its mount point.
    #[serde(default)]
    pub mounts: BTreeMap<String, Mount>,
}

/// What a system boots: the kernel's image, the initrd, and the kernel's command line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Boot {
    /// The kernel's image.
    pub kernel: String,
    /// The initrd.
    pub initrd: String,
    /// The kernel's command line.
    pub params: String,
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

impl Layout {
    /// Returns the layout `json` states: a system's `configuration.json`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] where `json` is not a layout.
    pub fn parse(json: &[u8]) -> Result<Layout> {
        serde_json::from_slice(json).map_err(|_| Error::Invalid {
            what: FILE,
            value: String::from_utf8_lossy(json).into_owned(),
        })
    }

    /// Returns whether the running system `self` reaches `to` only by a reboot: `to` boots
    /// another kernel, initrd or command line, or drops or changes a mount of `self`. A `to` that
    /// states no boot or no mounts changes none of it.
    pub fn reboots(&self, to: &Layout) -> bool {
        let boots = to.boot.is_some() && self.boot != to.boot;
        let mounts = !to.mounts.is_empty()
            && (self.mounts.iter()).any(|(at, mount)| to.mounts.get(at) != Some(mount));
        boots || mounts
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn layout(value: serde_json::Value) -> Layout {
        Layout::parse(value.to_string().as_bytes()).expect("a layout")
    }

    fn mount(what: &str) -> serde_json::Value {
        json!({ "what": what, "type": "none", "options": "bind" })
    }

    #[test]
    fn a_dropped_or_changed_mount_reboots_and_an_added_one_does_not() {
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

    #[test]
    fn another_kernel_initrd_or_command_line_reboots() {
        let boot = |kernel: &str, params: &str| {
            layout(
                json!({ "boot": { "kernel": kernel, "initrd": "/nix/store/b-initrd/initrd",
                                     "params": params } }),
            )
        };
        let before = boot("/nix/store/a-linux-6.18/Image", "console=ttyS0");
        assert!(!before.reboots(&before));
        assert!(before.reboots(&boot("/nix/store/c-linux-7.3.7/Image", "console=ttyS0")));
        assert!(before.reboots(&boot("/nix/store/a-linux-6.18/Image", "console=tty0")));
        assert!(Layout::default().reboots(&before));
        assert!(!before.reboots(&Layout::default()));
    }

    #[test]
    fn a_layout_ignores_what_else_the_file_states_and_refuses_what_is_not_one() {
        let stated = layout(json!({ "persistence": { "root": "/pool", "kept": [] }, "units": {} }));
        assert_eq!(stated, Layout::default());
        assert!(matches!(
            Layout::parse(b"\"layout\""),
            Err(Error::Invalid { .. })
        ));
    }
}
