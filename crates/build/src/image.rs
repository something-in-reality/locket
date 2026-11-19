//! [`Image`]: a composed system's raw GPT disk, built into the store, which [`Image::stamp`] copies
//! with a host's credential.
//!
//! Stamping copies a whole disk, so it blocks, as `std::fs` does: an async caller runs it with
//! `tokio::task::spawn_blocking`. It writes a temporary file beside its destination and persists
//! it there once complete, refusing a file already there.

use std::fs::File;
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};

use identity::{Credential, Format as _};
use nix::{Derivation, Output, StorePath};
use serde::Deserialize;
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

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
/// [`Cluster::boot_image`](crate::Cluster::boot_image) evaluates one, the host's own or the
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
/// use build::Cluster;
///
/// # async fn disk(
/// #     cluster: &Cluster<'_>,
/// #     host: &lock::Host,
/// #     credential: identity::Credential,
/// #     dir: &Path,
/// #     daemon: &mut nix::Daemon,
/// # ) -> Result<(), Box<dyn std::error::Error>> {
/// let image = cluster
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
/// Public as the output of [`Cluster::boot_image`](crate::Cluster::boot_image)'s derivation,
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
    /// The copy holds the host's seed in the clear. It is written beside `path` and persists there
    /// once complete, so a failure leaves nothing at `path`. This blocks.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the image fails to read or the copy fails to write, [`Error::Fat`] when
    /// the ESP fails to read or write as FAT, and [`Error::Persist`] when the copy fails to take
    /// its place, which includes a file already at `path`.
    pub fn stamp(&self, credential: &Credential, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let mut disk = NamedTempFile::new_in(directory(path))?;
        let mut image = fs_err::File::open(PathBuf::from(&self.store_path).join(DISK))?;
        io::copy(&mut image, disk.as_file_mut())?;
        write_credential(disk.as_file_mut(), self.esp.clone(), credential).map_err(|source| {
            Error::Fat {
                path: path.to_owned(),
                source,
            }
        })?;
        persist(disk, path)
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

/// Returns the directory a file at `path` is written in.
fn directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Persists `file` at `path`, refusing a file already there.
fn persist(file: NamedTempFile, path: &Path) -> Result<()> {
    file.persist_noclobber(path)
        .map(drop)
        .map_err(|error| Error::Persist {
            path: path.to_owned(),
            source: error.error,
        })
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
        file.write_all(&Zeroizing::new(credential.encode()))?;
        file.flush()?;
    }
    fat.unmount()
}
