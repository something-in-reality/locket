//! [`Image`]: a host's disk, stamped from a composed system's raw GPT disk with the host's
//! credential, and packed as GCE imports a disk.

use std::io::{self, Read as _, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use fs_err::os::unix::fs::OpenOptionsExt as _;
use identity::Credential;
use nix::StorePath;
use serde::Deserialize;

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

/// A host's disk: a copy of a composed system's raw GPT disk, whose ESP holds the host's
/// credential.
///
/// [`Image::stamp`] creates one from a built [`Configuration::image`](crate::Configuration::image),
/// and [`Image::pack`] writes it as GCE imports a disk.
///
/// # Examples
///
/// The provisioner's image for a cloud host: the generic system's disk, stamped and packed.
///
/// ```no_run
/// use std::path::Path;
///
/// use build::{Configuration, Image};
///
/// # async fn provision(
/// #     generic: Configuration<'_>,
/// #     credential: &identity::Credential,
/// #     dir: &Path,
/// # ) -> build::Result<()> {
/// let built = generic.image().await?.build(&dir.join("generic")).await?;
/// Image::stamp(&built, credential, dir.join("disk.raw"))?.pack(dir.join("disk.tar.gz"))?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Image {
    path: PathBuf,
}

impl Image {
    /// Copies the disk of `built`, a built [`Configuration::image`](crate::Configuration::image),
    /// to a new file at `path`, readable and writable by its owner alone, and writes `credential`
    /// at the root of the copy's ESP, named [`Credential::NAME`].
    ///
    /// The copy holds the host's seed in the clear.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the built image fails to read or the copy fails to create, which includes
    /// a file already at `path`. [`Error::Esp`] when the build's description of the disk names no
    /// ESP, and [`Error::Fat`] when the ESP fails to read or write as FAT.
    pub fn stamp(
        built: &StorePath,
        credential: &Credential,
        path: impl AsRef<Path>,
    ) -> Result<Image> {
        let built = PathBuf::from(built);
        let esp = esp(&built.join(PARTITIONS))?;
        let path = path.as_ref();
        let mut disk = fs_err::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        io::copy(&mut fs_err::File::open(built.join(DISK))?, &mut disk)?;
        write_credential(&mut disk, esp, credential).map_err(|source| Error::Fat {
            path: path.to_owned(),
            source,
        })?;
        Ok(Image {
            path: path.to_owned(),
        })
    }

    /// Returns the disk's file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes the disk as GCE imports one, to a new file at `path` readable and writable by its
    /// owner alone: a gzip tar of one file, `disk.raw`, the disk zero-padded to a whole GiB.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the disk fails to read or the tarball fails to write, which includes a
    /// file already at `path`.
    pub fn pack(&self, path: impl AsRef<Path>) -> Result<()> {
        let disk = fs_err::File::open(&self.path)?;
        let len = disk.metadata()?.len();
        let size = len.next_multiple_of(GIB);
        let tarball = fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path.as_ref())?;
        let mut tar = tar::Builder::new(GzEncoder::new(tarball, Compression::default()));
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(0o600);
        tar.append_data(
            &mut header,
            GCE_DISK,
            disk.chain(io::repeat(0).take(size - len)),
        )?;
        tar.into_inner()?.finish()?;
        Ok(())
    }
}

/// Returns the byte range of the ESP that `partitions`, systemd-repart's description of a disk,
/// names.
fn esp(partitions: &Path) -> Result<Range<u64>> {
    let refused = |source| Error::Esp {
        path: partitions.to_owned(),
        source,
    };
    let described: Vec<Partition> =
        serde_json::from_slice(&fs_err::read(partitions)?).map_err(|error| refused(Some(error)))?;
    described
        .into_iter()
        .find(|partition| partition.kind == "esp")
        .map(|esp| esp.offset..esp.offset + esp.raw_size)
        .ok_or_else(|| refused(None))
}

/// Writes `credential` as the file [`Credential::NAME`] at the root of the FAT volume at `esp` in
/// `disk`, replacing any file of that name.
fn write_credential(
    disk: &mut fs_err::File,
    esp: Range<u64>,
    credential: &Credential,
) -> io::Result<()> {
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
