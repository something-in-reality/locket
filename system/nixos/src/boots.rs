//! Whether a switch needs a reboot. `switch-to-configuration` loads no Linux or initrd, and does
//! not stop a filesystem in use that the new system removes or changes.

use std::collections::BTreeMap;

use host::{Error, Result};
use locket::schema::nix::Boots;
use serde::Deserialize;

/// A system's bootspec (RFC 0125), in its toplevel.
pub(crate) const BOOTSPEC: &str = "boot.json";

pub(crate) const FSTAB: &str = "etc/fstab";

#[derive(Deserialize)]
struct Bootspec {
    #[serde(rename = "org.nixos.bootspec.v1")]
    v1: Boots,
}

/// Returns what the system boots whose toplevel has these files, or lacks them.
pub(crate) fn read(bootspec: Option<&[u8]>, fstab: Option<&[u8]>) -> Result<Boots> {
    let boots = bootspec.map(|json| {
        let invalid = |_| Error::Invalid {
            what: BOOTSPEC,
            value: String::from_utf8_lossy(json).into_owned(),
        };
        serde_json::from_slice(json).map_err(invalid)
    });
    let boots = boots.transpose()?.map(|Bootspec { v1 }| v1);
    Ok(Boots {
        fstab: String::from_utf8_lossy(fstab.unwrap_or_default()).into_owned(),
        ..boots.unwrap_or_default()
    })
}

/// Returns why a switch from the running system `from` to `to` needs a reboot, or `None` if it
/// needs none: `to` boots something else, or removes or changes a mount of `from`.
pub(crate) fn restarts(from: &Boots, to: &Boots) -> Option<String> {
    let boots = [
        ("its kernel changes", from.kernel != to.kernel),
        ("its initrd changes", from.initrd != to.initrd),
        (
            "its kernel parameters change",
            from.kernel_params != to.kernel_params,
        ),
    ];
    let boots = boots.into_iter().find(|(_, differs)| *differs);
    let boots = boots.map(|(why, _)| why.to_owned());
    boots.or_else(|| {
        let after = mounts(&to.fstab);
        let mut before = mounts(&from.fstab).into_iter();
        before.find_map(|(at, mount)| match after.get(at) {
            None => Some(format!("the mount {at} goes")),
            Some(after) => (*after != mount).then(|| format!("the mount {at} changes")),
        })
    })
}

/// Returns what is mounted at each mount point of `fstab`, how, and with which options.
fn mounts(fstab: &str) -> BTreeMap<&str, [Option<&str>; 3]> {
    let lines = fstab.lines().map(str::trim);
    let lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
    let mounts = lines.map(|line| {
        let mut fields = line.split_whitespace();
        let (what, at) = (fields.next(), fields.next());
        (at.unwrap_or(line), [what, fields.next(), fields.next()])
    });
    mounts.collect()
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
    fn a_host_restarts_where_a_mount_is_removed_or_changed() {
        let why = |to: &str| {
            let [from, to] = [FSTAB, to].map(|fstab| read(None, Some(fstab.as_bytes())));
            restarts(&from.expect("an fstab"), &to.expect("an fstab"))
        };
        let added = format!("{FSTAB}/persist/srv /srv none bind\n");
        let removed = FSTAB.replace("/dev/disk/by-label/ESP /boot", "# /boot");
        let changed = FSTAB.replace("umask=0077", "umask=0022");
        assert_eq!(why(FSTAB), None);
        assert_eq!(why(&added), None);
        assert_eq!(why(&removed).as_deref(), Some("the mount /boot goes"));
        assert_eq!(why(&changed).as_deref(), Some("the mount /boot changes"));
    }
}
