//! [`Image`]: a composed system's raw GPT disk, built into the store, with its ESP's bounds, which
//! a [`provider::Image`] carries to the driver that copies it with a host's credential.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use declaration::Locket;
use identity::Name;
use nix::{Derivation, Output, StorePath};
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::system::System;

/// The file a built `system.build.image` holds its disk in: image.nix's `image.repart.name`, raw.
/// A guest's disk on its hypervisor has the same name.
pub(crate) const DISK: &str = "disk.raw";

/// The file beside it in which systemd-repart describes the disk's partitions.
const PARTITIONS: &str = "repart-output.json";

/// A partition, as systemd-repart's `--json` describes it: its type and its bytes on the disk.
#[derive(Deserialize)]
struct Partition {
    #[serde(rename = "type")]
    kind: String,
    offset: u64,
    raw_size: u64,
}

/// A composed system's disk image, built: `system.build.image` in the store, with its ESP's
/// bounds, read from systemd-repart's description when the image is built.
///
/// [`Evaluate::image`](crate::Evaluate::image) evaluates one, the host's own, and
/// [`Evaluate::base_image`](crate::Evaluate::base_image) the base image of its platform;
/// [`Derivation::build`](nix::Derivation::build) builds it.
///
/// # Examples
///
/// A new machine's disk: the image the host boots, stamped with its credential.
///
/// ```no_run
/// use std::path::Path;
///
/// use build::{Evaluate as _, Flake};
///
/// # async fn disk(
/// #     flake: &Flake<'_>,
/// #     host: &declaration::Host,
/// #     credential: identity::Credential<identity::Host>,
/// #     dir: &Path,
/// #     daemon: &mut nix::Daemon,
/// # ) -> Result<(), Box<dyn std::error::Error>> {
/// let built = flake
///     .base_image(host)
///     .await?
///     .build(daemon, &dir.join("base"), |_| {})
///     .await?;
/// let image = provider::Image {
///     path: built.disk(),
///     system: nix::Platform::Aarch64Linux,
///     esp: built.esp(),
/// };
/// let disk = dir.join("disk.raw");
/// tokio::task::spawn_blocking(move || image.stamp(&credential, disk)).await??;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Image {
    store_path: StorePath,
    esp: Range<u64>,
}

impl Image {
    /// Returns the image's store path.
    #[must_use]
    pub fn store_path(&self) -> &StorePath {
        &self.store_path
    }

    /// Returns the path of the image's disk in the store, a raw GPT disk carrying no credential.
    #[must_use]
    pub fn disk(&self) -> PathBuf {
        PathBuf::from(&self.store_path).join(DISK)
    }

    /// Returns the bytes of the disk's ESP, a FAT volume.
    #[must_use]
    pub fn esp(&self) -> Range<u64> {
        self.esp.clone()
    }
}

impl Output for Image {
    type Error = Error;

    /// Returns the image nix built from `derivation`, its ESP's bounds read from
    /// systemd-repart's description beside the disk.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the description fails to read, [`Error::Partitions`] when it fails to
    /// parse, and [`Error::Esp`] when it describes no ESP.
    fn from_derivation(derivation: &Derivation<Self>) -> Result<Self> {
        let store_path = derivation.out_path().clone();
        let esp = esp(&PathBuf::from(&store_path).join(PARTITIONS))?;
        Ok(Image { store_path, esp })
    }
}

/// Returns the byte range of the ESP that `partitions`, systemd-repart's description of a disk,
/// names.
fn esp(partitions: &Path) -> Result<Range<u64>> {
    let described: Vec<Partition> =
        serde_json::from_slice(&fs_err::read(partitions)?).map_err(|source| Error::Partitions {
            path: partitions.to_owned(),
            source,
        })?;
    if let Some(esp) = described.iter().find(|partition| partition.kind == "esp") {
        return Ok(esp.offset..esp.offset + esp.raw_size);
    }
    Err(Error::Esp {
        path: partitions.to_owned(),
        found: described
            .into_iter()
            .map(|partition| partition.kind)
            .collect(),
    })
}
/// Returns whether the NixOS host `host` boots an image of its own system rather than the base
/// image: when it is the first store host, which no log answers until it serves one, or when no
/// other host builds for its platform, so no job builds its system until it runs. `systems` holds
/// each host's evaluated system by name; a builder is a host whose system holds the core's unit
/// [`control::Unit::BUILDER`].
#[must_use]
pub fn boots_own_image(
    locket: &Locket,
    host: &declaration::Host,
    systems: &BTreeMap<Name, System>,
) -> bool {
    let builds = |other: &declaration::Host| {
        let system = systems.get(other.name());
        let units = system.into_iter().flat_map(|system| system.units.keys());
        units
            .into_iter()
            .any(|unit| unit.as_str() == control::Unit::BUILDER)
    };
    let others = locket.hosts().filter(|other| other.name() != host.name());
    let builders = others.filter(|other| other.system() == host.system() && builds(other));
    locket.store().first() == Some(host.name()) || builders.count() == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flake::tests::fixture_declaration;
    use crate::system::tests::composed;

    // In the fixture every NixOS host boots its own image: `dev-3` is the first store host, and
    // `dev-5` and `local-server` are each the one builder of their platform. Once `dev-3` builds
    // for its platform too, `dev-5` boots the base image, and `dev-3` still its own.
    #[test]
    fn the_bootstrap_boots_its_own_image() {
        let locket = fixture_declaration();
        let name = |text: &str| text.parse::<Name>().expect("a name");
        let own = |systems: &BTreeMap<Name, System>, host: &str| {
            let host = locket.host(&name(host)).expect("the host");
            boots_own_image(&locket, host, systems)
        };
        let hosts = ["dev-3", "dev-5", "local-server"];
        let mut systems: BTreeMap<Name, System> =
            hosts.map(|host| (name(host), composed(host))).into();
        assert_eq!(hosts.map(|host| own(&systems, host)), [true; 3]);
        let builder = systems[&name("dev-5")].units[&name("builder")].clone();
        let dev_3 = systems.get_mut(&name("dev-3")).expect("the system");
        dev_3.units.insert(name("builder"), builder);
        assert_eq!(hosts.map(|host| own(&systems, host)), [true, false, true]);
    }
}
