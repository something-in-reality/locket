//! [`Image`]: a composed system's raw GPT disk, built into the store, which [`Image::stamp`] copies
//! with a host's credential.
//!
//! Stamping copies a whole disk where its filesystem clones none, so it blocks, as `std::fs` does:
//! an async caller runs it with `tokio::task::spawn_blocking`. It writes the disk whole with
//! [`identity::file::create_new_from`], refusing a file already at its destination.

use std::fs::File;
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};

use identity::Credential;
use nix::{Derivation, Output, StorePath};
use serde::Deserialize;

use crate::error::{Error, Result};

/// The file a built `system.build.image` holds its disk in: image.nix's `image.repart.name`, raw.
const DISK: &str = "disk.raw";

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
/// [`Flake::boot_image`](crate::Flake::boot_image) evaluates one, the host's own or the
/// base image of its platform, and
/// [`Derivation::build`](nix::Derivation::build) builds it. [`Image::stamp`] copies it with a
/// host's credential.
///
/// # Examples
///
/// A new machine's disk: the image the host boots, stamped with its credential.
///
/// ```no_run
/// use std::path::Path;
///
/// use build::Flake;
///
/// # async fn disk(
/// #     flake: &Flake<'_>,
/// #     host: &declaration::Host,
/// #     credential: identity::Credential,
/// #     dir: &Path,
/// #     daemon: &mut nix::Daemon,
/// # ) -> Result<(), Box<dyn std::error::Error>> {
/// let image = flake
///     .boot_image(host)
///     .await?
///     .build(daemon, &dir.join("base"))
///     .await?;
/// let disk = dir.join("disk.raw");
/// tokio::task::spawn_blocking(move || image.stamp(&credential, disk)).await??;
/// # Ok(())
/// # }
/// ```
///
/// Public as the output of [`Flake::boot_image`](crate::Flake::boot_image)'s derivation,
/// which callers hold by inference.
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

    /// Copies the image's disk to a new file at `path`, readable and writable by its owner
    /// alone, with `credential` at the root of its ESP, named [`Credential::NAME`].
    ///
    /// The copy is a clone of the disk in the store where `path`'s filesystem holds the store and
    /// clones files, and otherwise a copy of its bytes ([`identity::file::create_new_from`]); the
    /// credential lands in the copy's own blocks, leaving the store's disk as it was. The copy
    /// holds the host's seed in the clear. It is written beside `path` and persists there once
    /// complete, so a failure leaves nothing at `path`. This blocks.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the image fails to read, the copy fails to write or to take its place,
    /// which includes a file already at `path`, and [`Error::Fat`] when the ESP fails to read or
    /// write as FAT.
    pub fn stamp(&self, credential: &Credential, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let image = PathBuf::from(&self.store_path).join(DISK);
        identity::file::create_new_from(image, path, 0o600, |disk| {
            write_credential(disk, self.esp.clone(), credential).map_err(|source| Error::Fat {
                path: path.to_owned(),
                source,
            })
        })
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

/// Writes `credential` as the file [`Credential::NAME`] at the root of the FAT volume at `esp` in
/// `disk`, replacing any file of that name.
fn write_credential(disk: &mut File, esp: Range<u64>, credential: &Credential) -> io::Result<()> {
    disk.seek(SeekFrom::Start(0))?;
    let volume = fscommon::StreamSlice::new(disk, esp.start, esp.end)?;
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new())?;
    {
        let mut file = fat.root_dir().create_file(Credential::NAME)?;
        file.truncate()?;
        file.write_all(&credential.to_bytes())?;
        file.flush()?;
    }
    fat.unmount()
}
