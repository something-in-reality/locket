//! [`Layout`]: what a NixOS system boots and mounts, as its toplevel states them in NixOS's own
//! files: the bootspec [`BOOTSPEC`] and the fstab [`FSTAB`].
//!
//! A system whose layout [`reboots`](Layout::reboots) against the running one's is booted into:
//! `switch-to-configuration` loads no Linux or initrd, and a filesystem in use that the new system
//! drops or changes does not stop.

use std::collections::BTreeMap;

use nix_store::{Error, Result};
use serde::Deserialize;

/// The file of a system's toplevel that states what it boots: its bootspec (RFC 0125).
pub(crate) const BOOTSPEC: &str = "boot.json";

/// The file of a system's toplevel that states what it mounts.
pub(crate) const FSTAB: &str = "etc/fstab";

/// What a system boots, and what it mounts by mount point; each is empty where its toplevel does
/// not state it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Layout {
    /// What the system boots.
    pub(crate) boot: Option<Boot>,
    /// Each filesystem of the system's fstab, by its mount point.
    pub(crate) mounts: BTreeMap<String, Mount>,
}

/// What a system boots, as its bootspec's `org.nixos.bootspec.v1` states it: Linux's image,
/// the initrd, and Linux's command line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Boot {
    /// Linux's image.
    pub(crate) kernel: String,
    /// The initrd; none where the system boots without one.
    #[serde(default)]
    pub(crate) initrd: Option<String>,
    /// Linux's command line, a parameter at a time.
    pub(crate) kernel_params: Vec<String>,
}

/// A system's bootspec, of which [`Boot`] is read.
#[derive(Deserialize)]
struct Bootspec {
    #[serde(rename = "org.nixos.bootspec.v1")]
    v1: Boot,
}

/// A mount: what is mounted, its type, and its options, comma-separated, as a line of the fstab
/// states them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mount {
    /// The device or the directory mounted.
    pub(crate) what: String,
    /// The filesystem's type, `none` for a bind.
    pub(crate) kind: String,
    /// The mount's options.
    pub(crate) options: String,
}

impl Layout {
    /// Returns the layout a toplevel's `bootspec` ([`BOOTSPEC`]) and `fstab` ([`FSTAB`]) state;
    /// a file `None` states none of the layout.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] where `bootspec` is no bootspec, or a line of `fstab` states
    /// fewer than a mount's three fields.
    pub(crate) fn read(bootspec: Option<&[u8]>, fstab: Option<&[u8]>) -> Result<Layout> {
        let boot = bootspec.map(boot).transpose()?;
        let mounts = fstab.map(mounts).transpose()?.unwrap_or_default();
        Ok(Layout { boot, mounts })
    }

    /// Returns whether the running system `self` reaches `to` only by a reboot: `to` boots
    /// another Linux, initrd or command line, or drops or changes a mount of `self`. A `to` that
    /// states no boot or no mounts changes none of it.
    pub(crate) fn reboots(&self, to: &Layout) -> bool {
        let boots = to.boot.is_some() && self.boot != to.boot;
        let mounts = !to.mounts.is_empty()
            && (self.mounts.iter()).any(|(at, mount)| to.mounts.get(at) != Some(mount));
        boots || mounts
    }
}

/// Returns what the bootspec `json` states a system boots.
fn boot(json: &[u8]) -> Result<Boot> {
    let invalid = || Error::Invalid {
        what: BOOTSPEC,
        value: String::from_utf8_lossy(json).into_owned(),
    };
    serde_json::from_slice::<Bootspec>(json)
        .map(|bootspec| bootspec.v1)
        .map_err(|_| invalid())
}

/// Returns each mount the fstab `fstab` states, by its mount point: a line's device, mount point,
/// type and options, a comment or an empty line stating none.
fn mounts(fstab: &[u8]) -> Result<BTreeMap<String, Mount>> {
    let fstab = String::from_utf8_lossy(fstab);
    let lines = fstab.lines().map(str::trim);
    let lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
    lines
        .map(|line| {
            let mut fields = line.split_whitespace();
            match (fields.next(), fields.next(), fields.next()) {
                (Some(what), Some(at), Some(kind)) => {
                    let options = fields.next().unwrap_or("defaults");
                    let mount = Mount {
                        what: what.to_owned(),
                        kind: kind.to_owned(),
                        options: options.to_owned(),
                    };
                    Ok((at.to_owned(), mount))
                }
                _ => Err(Error::Invalid {
                    what: FSTAB,
                    value: line.to_owned(),
                }),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Returns the bootspec of a system booting `kernel` with `params`.
    fn bootspec(kernel: &str, params: &[&str]) -> Vec<u8> {
        json!({
            "org.nixos.bootspec.v1": {
                "init": "/nix/store/a-nixos-system/init",
                "initrd": "/nix/store/b-initrd/initrd",
                "kernel": kernel,
                "kernelParams": params,
                "label": "NixOS 26.11",
                "system": "x86_64-linux",
                "toplevel": "/nix/store/a-nixos-system",
            },
            "org.nixos.specialisation.v1": {},
        })
        .to_string()
        .into_bytes()
    }

    fn layout(bootspec: Option<&[u8]>, fstab: Option<&str>) -> Layout {
        Layout::read(bootspec, fstab.map(str::as_bytes)).expect("a layout")
    }

    const POOL: &str = "\
# This is a generated file.
none / tmpfs mode=0755 0 0
/pool/nix /nix none bind 0 0
/pool/var /var none bind 0 0
";

    #[test]
    fn a_dropped_or_changed_mount_reboots_and_an_added_one_does_not() {
        let before = layout(None, Some(POOL));
        let added = layout(
            None,
            Some(&format!("{POOL}/pool/a /var/lib/a none bind 0 0\n")),
        );
        let dropped = layout(
            None,
            Some(&POOL.replace("/pool/var /var none bind 0 0\n", "")),
        );
        let changed = layout(
            None,
            Some(&POOL.replace("/pool/var /var", "/pool/other /var")),
        );
        assert!(!before.reboots(&before));
        assert!(!before.reboots(&added));
        assert!(before.reboots(&dropped));
        assert!(before.reboots(&changed));
        assert!(!Layout::default().reboots(&dropped));
        assert!(!before.reboots(&Layout::default()));
    }

    #[test]
    fn another_kernel_initrd_or_command_line_reboots() {
        let before = bootspec("/nix/store/a-linux-6.18/Image", &["console=ttyS0"]);
        let before = layout(Some(&before), None);
        assert!(!before.reboots(&before));
        let kernel = bootspec("/nix/store/c-linux-7.3.7/Image", &["console=ttyS0"]);
        assert!(before.reboots(&layout(Some(&kernel), None)));
        let params = bootspec("/nix/store/a-linux-6.18/Image", &["console=tty0"]);
        assert!(before.reboots(&layout(Some(&params), None)));
        assert!(Layout::default().reboots(&before));
        assert!(!before.reboots(&Layout::default()));
    }

    #[test]
    fn a_bootspec_is_read_of_its_version_and_what_is_none_is_refused() {
        let read = layout(Some(&bootspec("/nix/store/k/Image", &["quiet"])), None);
        let expected = Boot {
            kernel: "/nix/store/k/Image".into(),
            initrd: Some("/nix/store/b-initrd/initrd".into()),
            kernel_params: vec!["quiet".into()],
        };
        assert_eq!(read.boot, Some(expected));
        for invalid in [&b"\"layout\""[..], b"{}"] {
            assert!(matches!(
                Layout::read(Some(invalid), None),
                Err(Error::Invalid { .. })
            ));
        }
    }

    #[test]
    fn an_fstab_line_of_fewer_than_three_fields_is_refused() {
        assert!(matches!(
            Layout::read(None, Some(b"/dev/sda1 /boot\n")),
            Err(Error::Invalid { .. })
        ));
    }
}
