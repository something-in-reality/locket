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
