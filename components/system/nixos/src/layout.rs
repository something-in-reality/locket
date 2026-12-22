//! [`Layout`]: what a NixOS system boots and mounts, as declared in its toplevel by NixOS's own
//! files, the bootspec [`BOOTSPEC`] and the fstab [`FSTAB`].
//!
//! A system whose layout [`reboots`](Layout::reboots) relative to the running system's layout is
//! switched to by rebooting, because `switch-to-configuration` does not load a new Linux kernel or
//! initrd, and does not stop a filesystem in use that the new system removes or changes.

use std::collections::BTreeMap;

use serde::Deserialize;
use system::{Error, Result};

/// The file in a system's toplevel that declares what it boots: its bootspec (RFC 0125).
pub(crate) const BOOTSPEC: &str = "boot.json";

/// The file in a system's toplevel that declares what it mounts.
pub(crate) const FSTAB: &str = "etc/fstab";

/// What a system boots, and what it mounts, keyed by mount point. Each is empty if the toplevel
/// does not declare it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Layout {
    /// What the system boots.
    pub(crate) boot: Option<Boot>,
    /// The filesystems in the system's fstab, keyed by mount point.
    pub(crate) mounts: BTreeMap<String, Mount>,
}

/// What a system boots, as declared by `org.nixos.bootspec.v1` in its bootspec: the Linux image,
/// the initrd, and the Linux command line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Boot {
    /// The Linux image.
    pub(crate) kernel: String,
    /// The initrd, or `None` if the system boots without one.
    #[serde(default)]
    pub(crate) initrd: Option<String>,
    /// The Linux command line, one parameter per element.
    pub(crate) kernel_params: Vec<String>,
}

/// A system's bootspec, from which [`Boot`] is read.
#[derive(Deserialize)]
struct Bootspec {
    #[serde(rename = "org.nixos.bootspec.v1")]
    v1: Boot,
}

/// A mount, as declared by a line of the fstab: what is mounted, its type, and its
/// comma-separated options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mount {
    /// The device or directory that is mounted.
    pub(crate) what: String,
    /// The filesystem type, `none` for a bind mount.
    pub(crate) kind: String,
    /// The mount's options.
    pub(crate) options: String,
}

impl Layout {
    /// Returns the layout declared by a toplevel's `bootspec` ([`BOOTSPEC`]) and `fstab`
    /// ([`FSTAB`]). A file that is `None` contributes nothing to the layout.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if `bootspec` is not a valid bootspec, or if a line of `fstab`
    /// has fewer than the three fields a mount requires.
    pub(crate) fn read(bootspec: Option<&[u8]>, fstab: Option<&[u8]>) -> Result<Layout> {
        let boot = bootspec.map(boot).transpose()?;
        let mounts = fstab.map(mounts).transpose()?.unwrap_or_default();
        Ok(Layout { boot, mounts })
    }

    /// Returns whether switching from the running system `self` to `to` requires a reboot: if
    /// `to` boots a different Linux image, initrd or command line, or removes or changes a mount
    /// of `self`. If `to` declares no boot or no mounts, that part is treated as unchanged.
    pub(crate) fn reboots(&self, to: &Layout) -> bool {
        let boots = to.boot.is_some() && self.boot != to.boot;
        let mounts = !to.mounts.is_empty()
            && (self.mounts.iter()).any(|(at, mount)| to.mounts.get(at) != Some(mount));
        boots || mounts
    }
}

/// Returns what a system boots, as declared by the bootspec `json`.
fn boot(json: &[u8]) -> Result<Boot> {
    let invalid = || Error::Invalid {
        what: BOOTSPEC,
        value: String::from_utf8_lossy(json).into_owned(),
    };
    serde_json::from_slice::<Bootspec>(json)
        .map(|bootspec| bootspec.v1)
        .map_err(|_| invalid())
}

/// Returns each mount declared in `fstab`, keyed by mount point. Each line contains a device,
/// mount point, type and options; comments and empty lines are ignored.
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
    use super::*;

    /// Returns the bootspec of a system that boots `kernel` and `initrd` with `parameter`.
    fn bootspec(kernel: &str, initrd: &str, parameter: &str) -> String {
        format!(
            r#"{{
                "org.nixos.bootspec.v1": {{
                    "init": "/nix/store/a-nixos/init",
                    "initrd": "/nix/store/{initrd}/initrd",
                    "kernel": "/nix/store/{kernel}/Image",
                    "kernelParams": ["{parameter}", "loglevel=4"],
                    "label": "NixOS 26.11",
                    "system": "aarch64-linux",
                    "toplevel": "/nix/store/a-nixos"
                }},
                "org.nixos.specialisation.v1": {{}}
            }}"#
        )
    }

    /// The fstab of a host, as NixOS writes it.
    const FSTAB: &str = "\
# This is a generated file.  Do not edit!

# Filesystems.
/dev/disk/by-label/ESP /boot vfat umask=0077 0 2
/dev/disk/by-label/persist /persist ext4 x-initrd.mount 0 2
/persist/nix /nix none bind,x-initrd.mount
";

    #[test]
    fn a_host_reboots_into_what_a_switch_in_place_does_not_change() {
        let layout = |bootspec: &str, fstab: &str| {
            let fstab = (!fstab.is_empty()).then_some(fstab.as_bytes());
            let bootspec = (!bootspec.is_empty()).then_some(bootspec.as_bytes());
            Layout::read(bootspec, fstab).expect("NixOS's own files")
        };
        let boots = bootspec("linux", "initrd", "quiet");
        let runs = layout(&boots, FSTAB);
        let more = format!("{FSTAB}/persist/srv /srv none bind\n");
        let less = FSTAB.replace("/dev/disk/by-label/ESP /boot", "# /boot");
        let other = FSTAB.replace("umask=0077", "umask=0022");
        for (to, reboots) in [
            (layout(&boots, FSTAB), false),
            (layout(&bootspec("linux-2", "initrd", "quiet"), FSTAB), true),
            (layout(&bootspec("linux", "initrd-2", "quiet"), FSTAB), true),
            (layout(&bootspec("linux", "initrd", "debug"), FSTAB), true),
            (layout(&boots, &more), false),
            (layout(&boots, &less), true),
            (layout(&boots, &other), true),
            (layout("", FSTAB), false),
            (layout(&boots, ""), false),
        ] {
            assert_eq!(runs.reboots(&to), reboots, "{to:#?}");
        }
    }

    #[test]
    fn a_file_that_does_not_say_what_it_should_is_refused() {
        assert!(Layout::read(Some(b"{}"), None).is_err());
        assert!(Layout::read(Some(b"no json"), None).is_err());
        assert!(Layout::read(None, Some(b"/dev/vda1 /boot\n")).is_err());
    }
}
