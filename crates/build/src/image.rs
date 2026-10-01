//! [`Image`]: a composed system's raw GPT disk, and the copies a host takes of it: stamped with its
//! credential, and packed as GCE imports a disk.

use std::io::{self, Read as _, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use fs_err::os::unix::fs::OpenOptionsExt as _;
use gpt::GptConfig;
use gpt::partition_types::EFI;
use identity::Credential;
use nix::StorePath;

use crate::error::{Error, Result};

/// The file a built `system.build.image` holds its disk in: image.nix's `image.repart.name`, raw.
const DISK: &str = "disk.raw";

/// The name GCE reads the disk under, inside the tarball.
const GCE_DISK: &str = "disk.raw";

/// The size GCE requires a disk to be a multiple of.
const GIB: u64 = 1 << 30;

/// A composed system's raw GPT disk: an ESP holding systemd-boot and the system's boot entry, and
/// the pool holding the system's closure.
///
/// [`Image::from`] reads the disk a built [`Configuration::image`](crate::Configuration::image)
/// holds. [`Image::stamp`] copies it for one host with the host's credential, and [`Image::pack`]
/// writes a disk as GCE imports one.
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
/// let stamped = Image::from(&built).stamp(credential, dir.join("disk.raw"))?;
/// stamped.pack(dir.join("disk.tar.gz"))?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Image {
    path: PathBuf,
}

impl Image {
    /// Returns the image's file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Copies the image to a new file at `path`, readable and writable by its owner alone, and
    /// writes `credential` at the root of the copy's ESP, named [`Credential::NAME`].
    ///
    /// The copy holds the host's seed in the clear.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the image fails to read or the copy fails to create, which includes a
    /// file already at `path`. [`Error::PartitionTable`] when the copy's partition table fails to
    /// read, [`Error::Esp`] when it holds no ESP, and [`Error::Fat`] when the ESP fails to read or
    /// write as FAT.
    pub fn stamp(&self, credential: &Credential, path: impl AsRef<Path>) -> Result<Image> {
        let path = path.as_ref();
        let mut disk = fs_err::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        io::copy(&mut fs_err::File::open(&self.path)?, &mut disk)?;
        let esp = esp(&mut disk, path)?;
        write_credential(&mut disk, esp, credential).map_err(|source| Error::Fat {
            path: path.to_owned(),
            source,
        })?;
        Ok(Image {
            path: path.to_owned(),
        })
    }

    /// Writes the image as GCE imports a disk, to a new file at `path` readable and writable by
    /// its owner alone: a gzip tar of one file, `disk.raw`, the image zero-padded to a whole GiB.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the image fails to read or the tarball fails to write, which includes a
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

impl From<&StorePath> for Image {
    /// Returns the image a built [`Configuration::image`](crate::Configuration::image) holds.
    fn from(out: &StorePath) -> Self {
        Image {
            path: PathBuf::from(out).join(DISK),
        }
    }
}

/// Returns the byte range of the ESP in `disk`, the image at `path`.
fn esp(disk: &mut fs_err::File, path: &Path) -> Result<Range<u64>> {
    let table = GptConfig::new()
        .open_from_device(&mut *disk)
        .map_err(|source| Error::PartitionTable {
            path: path.to_owned(),
            source,
        })?;
    let block = *table.logical_block_size();
    let esp = table
        .partitions()
        .values()
        .find(|partition| partition.part_type_guid.guid == EFI.guid)
        .ok_or_else(|| Error::Esp {
            path: path.to_owned(),
        })?;
    let start = esp.bytes_start(block)?;
    Ok(start..start + esp.bytes_len(block)?)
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
