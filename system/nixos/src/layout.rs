//! What a NixOS system boots and mounts, as its own files say. `switch-to-configuration` loads no
//! Linux or initrd, and does not stop a filesystem in use that the new system removes or changes,
//! so a switch that needs either is made by a reboot.

use std::collections::BTreeMap;

use host::{Error, Result};
use serde::Deserialize;

/// A system's bootspec (RFC 0125), in its toplevel.
pub(crate) const BOOTSPEC: &str = "boot.json";

pub(crate) const FSTAB: &str = "etc/fstab";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Layout {
    pub(crate) boot: Option<Boot>,
    /// By mount point.
    pub(crate) mounts: BTreeMap<String, Mount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Boot {
    pub(crate) kernel: String,
    #[serde(default)]
    pub(crate) initrd: Option<String>,
    pub(crate) kernel_params: Vec<String>,
}

#[derive(Deserialize)]
struct Bootspec {
    #[serde(rename = "org.nixos.bootspec.v1")]
    v1: Boot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mount {
    pub(crate) what: String,
    pub(crate) kind: String,
    pub(crate) options: String,
}

impl Layout {
    pub(crate) fn read(bootspec: Option<&[u8]>, fstab: Option<&[u8]>) -> Result<Layout> {
        let boot = bootspec.map(boot).transpose()?;
        let mounts = fstab.map(mounts).transpose()?.unwrap_or_default();
        Ok(Layout { boot, mounts })
    }

    /// Returns whether a switch from the running system `self` to `to` needs a reboot: `to` boots
    /// something else, or removes or changes a mount of `self`. A file that `to` lacks says
    /// nothing.
    pub(crate) fn reboots(&self, to: &Layout) -> bool {
        let boots = to.boot.is_some() && self.boot != to.boot;
        let mounts = !to.mounts.is_empty()
            && (self.mounts.iter()).any(|(at, mount)| to.mounts.get(at) != Some(mount));
        boots || mounts
    }
}

fn boot(json: &[u8]) -> Result<Boot> {
    let invalid = || Error::Invalid {
        what: BOOTSPEC,
        value: String::from_utf8_lossy(json).into_owned(),
    };
    serde_json::from_slice::<Bootspec>(json)
        .map(|bootspec| bootspec.v1)
        .map_err(|_| invalid())
}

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

    const FSTAB: &str = "\
# This is a generated file.  Do not edit!
/dev/disk/by-label/ESP /boot vfat umask=0077 0 2
/persist/nix /nix none bind,x-initrd.mount
";

    #[test]
    fn a_host_reboots_where_a_mount_is_removed_or_changed() {
        let layout = |fstab: &str| Layout::read(None, Some(fstab.as_bytes())).expect("an fstab");
        let added = format!("{FSTAB}/persist/srv /srv none bind\n");
        let removed = FSTAB.replace("/dev/disk/by-label/ESP /boot", "# /boot");
        let changed = FSTAB.replace("umask=0077", "umask=0022");
        for (to, reboots) in [
            (FSTAB, false),
            (added.as_str(), false),
            (removed.as_str(), true),
            (changed.as_str(), true),
        ] {
            assert_eq!(layout(FSTAB).reboots(&layout(to)), reboots, "{to}");
        }
    }
}
