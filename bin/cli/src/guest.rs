//! A guest's disk on its hypervisor: the image `belmont build <guest>` writes, at the path the
//! hypervisor's daemon for the guest boots from, extended to the size the guest declares.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Name, Root, Seed};
use nix::Daemon;

/// The directory of a hypervisor's guests' disks. The root command `belmont build` prints for a
/// darwin host creates it owned by root and the group `admin`, mode 0770, so an administrator's
/// `belmont apply` writes a new guest's disk in it.
pub(crate) const GUESTS: &str = "/var/lib/belmont/guests";

/// A guest's disk that `apply` writes on this machine, the guest's hypervisor.
#[derive(Debug)]
pub(crate) struct Disk<'a> {
    guest: &'a lock::Host,
    path: PathBuf,
    size: u64,
    replace: bool,
}

/// Returns the disk of each guest of the host this machine is that `apply` writes: each guest
/// with no disk at its path, and each guest `replace` names.
///
/// # Errors
///
/// Refuses when `replace` names a guest whose hypervisor is another machine, or when a disk's
/// path fails to read.
pub(crate) fn plan<'a>(
    declaration: &'a lock::Declaration,
    replace: &BTreeSet<Name>,
) -> Result<Vec<Disk<'a>>> {
    let here = declaration.hosts().find(|host| is_here(host.name()));
    for name in replace {
        let Some(guest) = declaration.host(name)?.guest() else {
            continue;
        };
        if here.is_none_or(|here| here.name() != guest.hypervisor()) {
            bail!(
                "--replace names guest `{name}`, whose disk is on host `{}`; run `belmont apply` \
                 there",
                guest.hypervisor()
            );
        }
    }
    let Some(here) = here else {
        return Ok(Vec::new());
    };
    let mut disks = Vec::new();
    for (guest, size) in declaration
        .guests(here)
        .filter_map(|host| Some((host, host.guest()?.disk())))
    {
        let path = path(guest.name());
        let replace = replace.contains(guest.name());
        let exists = path
            .try_exists()
            .with_context(|| format!("reading {}", path.display()))?;
        if replace || !exists {
            disks.push(Disk {
                guest,
                path,
                size,
                replace,
            });
        }
    }
    Ok(disks)
}

impl Disk<'_> {
    /// Writes the disk: removes the one there when it replaces it, writes the guest's image with
    /// its credential as `belmont build` writes it, and extends the file to the guest's declared
    /// size, into which the guest's first boot grows its pool. Returns what it wrote.
    pub(crate) async fn write(
        &self,
        cluster: &build::Cluster<'_>,
        root: &Seed<Root>,
        daemon: &mut Daemon,
    ) -> Result<String> {
        let name = self.guest.name();
        if self.replace {
            match fs_err::remove_file(&self.path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                removed => removed?,
            }
        }
        let image = crate::build::image(cluster, root, name, daemon, self.path.clone())
            .await
            .with_context(|| {
                format!(
                    "writing guest `{name}`'s disk; the root command `belmont build <hypervisor>` \
                     prints creates {GUESTS}"
                )
            })?;
        let disk = fs_err::OpenOptions::new().write(true).open(&self.path)?;
        let written = disk.metadata()?.len();
        if written < self.size {
            disk.set_len(self.size)?;
        }
        Ok(format!(
            "wrote guest `{name}`'s disk {}: {image}, {} bytes",
            self.path.display(),
            written.max(self.size)
        ))
    }
}

impl fmt::Display for Disk<'_> {
    /// Writes the plan's line of the disk, for standard error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.guest.name();
        let path = self.path.display();
        match self.replace {
            true => write!(
                f,
                "--replace: guest `{name}`'s disk {path} is deleted and written again; the guest \
                 runs from it at its next start"
            ),
            false => write!(f, "guest `{name}` has no disk at {path}: apply writes it"),
        }
    }
}

/// Returns the path of guest `name`'s disk.
fn path(name: &Name) -> PathBuf {
    Path::new(GUESTS).join(format!("{name}.raw"))
}

/// Returns whether this machine is the host `name`: the composition sets each host's host name
/// to its name.
fn is_here(name: &Name) -> bool {
    let uname = rustix::system::uname();
    names(&uname.nodename().to_string_lossy(), name)
}

/// Returns whether the machine whose host name is `nodename` is the host `name`: whether the
/// first label of `nodename` is `name`, as macOS appends `.local` to it.
fn names(nodename: &str, name: &Name) -> bool {
    nodename
        .split('.')
        .next()
        .is_some_and(|label| label.eq_ignore_ascii_case(name.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // A machine is the host whose name is the first label of its host name, in any case.
    #[test]
    fn machine_is_the_host_its_host_name_names() {
        let laptop: Name = "laptop".parse().expect("a name");
        for nodename in ["laptop", "laptop.local", "Laptop.local"] {
            assert!(names(nodename, &laptop), "{nodename}");
        }
        for nodename in ["dev", "laptop-2", "mac.laptop", ""] {
            assert!(!names(nodename, &laptop), "{nodename}");
        }
    }

    #[test]
    fn disk_is_named_after_its_guest() {
        let dev: Name = "dev".parse().expect("a name");
        assert_eq!(path(&dev), Path::new("/var/lib/belmont/guests/dev.raw"));
    }
}
