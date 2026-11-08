//! [`Image`]: a composed system's raw GPT disk, built into the store, and [`Disk`], a host's copy
//! of one holding its credential, which packs as GCE imports a disk.
//!
//! Stamping and packing copy a whole disk, so both block, as `std::fs` does: an async caller runs
//! them with `tokio::task::spawn_blocking`. Each writes a temporary file beside its destination
//! and persists it there once complete, refusing a file already there.

use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use identity::Credential;
use nix::{Output, StorePath};
use serde::Deserialize;
use tempfile::NamedTempFile;

use crate::error::{Error, Result};

/// The file a built `system.build.image` holds its disk in: image.nix's `image.repart.name`, raw.
const DISK: &str = "disk.raw";

/// The file beside it in which systemd-repart describes the disk's partitions.
const PARTITIONS: &str = "repart-output.json";

/// The name GCE reads the disk under, inside the tarball.
const GCE_DISK: &str = "disk.raw";

/// The size GCE requires a disk to be a multiple of.
const GIB: u64 = 1 << 30;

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
/// [`Cluster::image`](crate::Cluster::image) and
/// [`Cluster::generic_image`](crate::Cluster::generic_image) evaluate one, and
/// [`Derivation::build`](nix::Derivation::build) builds it. [`Image::stamp`] copies it with a
/// host's credential.
///
/// # Examples
///
/// The provisioner's disk for a cloud host: the generic image, stamped and packed.
///
/// ```no_run
/// use std::path::Path;
///
/// use build::Cluster;
/// use nix::Platform;
///
/// # async fn provision(
/// #     cluster: &Cluster,
/// #     credential: identity::Credential,
/// #     dir: &Path,
/// #     daemon: &mut nix::Daemon,
/// # ) -> Result<(), Box<dyn std::error::Error>> {
/// let image = cluster
///     .generic_image(Platform::X86_64Linux)
///     .await?
///     .build(daemon, &dir.join("generic"))
///     .await?;
/// let (raw, tarball) = (dir.join("disk.raw"), dir.join("disk.tar.gz"));
/// tokio::task::spawn_blocking(move || image.stamp(&credential, raw)?.pack(tarball)).await??;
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
    pub fn stamp(&self, credential: &Credential, path: impl AsRef<Path>) -> Result<Disk> {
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
        persist(disk, path)?;
        Ok(Disk {
            path: path.to_owned(),
        })
    }
}

impl Output for Image {
    type Error = Error;

    /// Returns the image nix built at `out_path`, its ESP's bounds read from systemd-repart's
    /// description beside the disk.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the description fails to read, [`Error::Partitions`] when it fails to
    /// parse, and [`Error::Esp`] when it describes no ESP.
    fn from_out_path(out_path: StorePath) -> Result<Self> {
        let esp = esp(&PathBuf::from(&out_path).join(PARTITIONS))?;
        Ok(Image {
            store_path: out_path,
            esp,
        })
    }
}

/// A host's disk: a copy of an [`Image`] whose ESP holds the host's credential, outside the store
/// and readable by its owner alone.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Disk {
    path: PathBuf,
}

impl Disk {
    /// Returns the disk's file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes the disk as GCE imports one to a new file at `path`, readable and writable by its
    /// owner alone: a gzip tar of one file, `disk.raw`, the disk zero-padded to a whole GiB.
    ///
    /// The tarball is written beside `path` and persists there once complete. This blocks.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the disk fails to read or the tarball fails to write, and
    /// [`Error::Persist`] when the tarball fails to take its place, which includes a file already
    /// at `path`.
    pub fn pack(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let disk = fs_err::File::open(&self.path)?;
        let len = disk.metadata()?.len();
        let size = len.next_multiple_of(GIB);
        let mut tarball = NamedTempFile::new_in(directory(path))?;
        let mut tar = tar::Builder::new(GzEncoder::new(
            tarball.as_file_mut(),
            Compression::default(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(0o600);
        tar.append_data(
            &mut header,
            GCE_DISK,
            disk.chain(io::repeat(0).take(size - len)),
        )?;
        tar.into_inner()?.finish()?;
        persist(tarball, path)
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
        file.write_all(&credential.to_bytes())?;
        file.flush()?;
    }
    fat.unmount()
}
