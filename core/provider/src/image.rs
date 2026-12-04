//! [`Image`], a disk image a host's machine boots, and [`volume`], a volume that carries a host's
//! credential.
//!
//! [`Image::decompress`] writes the raw disk of a zstd-compressed image and reads its ESP from its
//! partition table. [`Image::stamp`] copies an image with the host's credential on its ESP.
//! [`volume`] writes the FAT volume labelled `locket` that carries the credential to a disk that
//! holds none; the host's system takes it at its first boot.
//!
//! Each blocks, as `std::fs` does: an async caller runs it with `tokio::task::spawn_blocking`.
//! Each writes its file whole with [`identity::file`], refusing a file already at its
//! destination, so a failure leaves nothing there.

use std::fs::File;
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};

use identity::{Credential, Host};
use nix::Platform;

/// The label of a volume that carries a credential, which a host's system finds it by.
const VOLUME_LABEL: &[u8; 11] = b"locket     ";

/// The size of a volume that carries a credential, a FAT12 volume with room for the one file.
const VOLUME: u64 = 1 << 20;

/// A raw GPT disk image a NixOS host's machine boots, its ESP holding no credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// The raw disk image.
    pub path: PathBuf,
    /// The platform it boots.
    pub system: Platform,
    /// The bytes of its ESP on the disk, a FAT volume.
    pub esp: Range<u64>,
}

impl Image {
    /// Decompresses `compressed`, a raw GPT disk of `system` compressed by zstd, into a new file at
    /// `path`, and returns that disk as an image, its ESP's bounds read from its partition table.
    /// This blocks.
    ///
    /// # Errors
    ///
    /// When `compressed` fails to read or to decompress, the disk fails to write or to take its
    /// place, which includes a file already at `path`, or its partition table fails to read or
    /// names no ESP, both of kind [`InvalidData`](io::ErrorKind::InvalidData).
    pub fn decompress(
        compressed: impl AsRef<Path>,
        system: Platform,
        path: impl Into<PathBuf>,
    ) -> io::Result<Image> {
        let path = path.into();
        let mut esp = None;
        identity::file::create_new(&path, 0o644, |disk| {
            zstd::stream::copy_decode(File::open(compressed)?, &mut *disk)?;
            esp = Some(self::esp(disk)?);
            io::Result::Ok(())
        })?;
        let esp = esp.expect("a disk written whole has its ESP read");
        Ok(Image { path, system, esp })
    }

    /// Copies the image to a new file at `path`, readable and writable by its owner alone, with
    /// `credential` at the root of its ESP, named [`Credential::NAME`].
    ///
    /// The copy is a clone where `path`'s filesystem clones files
    /// ([`identity::file::create_new_from`]); the credential lands in the copy's own blocks,
    /// leaving the image as it was. The copy holds the host's seed in the clear. This blocks.
    ///
    /// # Errors
    ///
    /// When the image fails to read, the copy fails to write or to take its place, which
    /// includes a file already at `path`, or the ESP fails to read or write as FAT.
    pub fn stamp(&self, credential: &Credential<Host>, path: impl AsRef<Path>) -> io::Result<()> {
        identity::file::create_new_from(&self.path, path, 0o600, |disk| {
            write_credential(disk, self.esp.clone(), credential)
        })
    }
}

/// Writes a new file at `path`, readable and writable by its owner alone: a FAT volume of 1 MiB
/// labelled `locket`, holding `credential` at its root, named [`Credential::NAME`]. A host whose
/// disk carries no credential takes it from such a volume at its first boot, and removes it from
/// the volume. The volume holds the host's seed in the clear. This blocks.
///
/// # Errors
///
/// When the file fails to write, which includes a file already at `path`, or the volume fails
/// to format or write.
pub fn volume(credential: &Credential<Host>, path: impl AsRef<Path>) -> io::Result<()> {
    identity::file::create_new(path, 0o600, |file| {
        file.set_len(VOLUME)?;
        let options = fatfs::FormatVolumeOptions::new().volume_label(*VOLUME_LABEL);
        fatfs::format_volume(&mut *file, options)?;
        write_credential(file, 0..VOLUME, credential)
    })
}

/// Returns the bytes of the ESP the partition table of `disk` names, of 512-byte sectors as
/// image.nix writes it.
fn esp(disk: &mut File) -> io::Result<Range<u64>> {
    let table = gpt::GptConfig::new().open_from_device(&mut *disk);
    let table = table.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let sector = *table.logical_block_size();
    let esp = (table.partitions().values())
        .find(|partition| partition.part_type_guid == gpt::partition_types::EFI)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "missing ESP in the disk's partition table",
            )
        })?;
    let start = esp.bytes_start(sector)?;
    Ok(start..start + esp.bytes_len(sector)?)
}

/// Writes `credential` as the file [`Credential::<Host>::NAME`] at the root of the FAT volume at
/// `bytes` in `disk`, replacing any file of that name.
fn write_credential(
    disk: &mut File,
    bytes: Range<u64>,
    credential: &Credential<Host>,
) -> io::Result<()> {
    disk.seek(SeekFrom::Start(0))?;
    let volume = fscommon::StreamSlice::new(disk, bytes.start, bytes.end)?;
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new())?;
    {
        let mut file = fat.root_dir().create_file(Credential::<Host>::NAME)?;
        file.truncate()?;
        file.write_all(&credential.to_bytes())?;
        file.flush()?;
    }
    fat.unmount()
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt as _;

    use identity::{Names, Root, Seed};

    use super::*;

    fn credential() -> Credential<Host> {
        let names = Names {
            locket: "home".parse().expect("a name"),
            host: "dev".parse().expect("a name"),
        };
        Credential::new(&Seed::<Root>::generate(), names, &[], None)
    }

    /// The label of the FAT volume at `bytes` of the file at `path`, the names at its root, and
    /// the bytes of its file `locket`, if any.
    fn read(path: &Path, bytes: Range<u64>) -> (String, Vec<String>, Option<Vec<u8>>) {
        let file = File::open(path).expect("the file");
        let volume = fscommon::StreamSlice::new(file, bytes.start, bytes.end).expect("its bytes");
        let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new()).expect("a FAT volume");
        let root = fat.root_dir();
        let names = root
            .iter()
            .map(|entry| entry.expect("an entry").file_name());
        let held = root
            .open_file(Credential::<Host>::NAME)
            .ok()
            .map(|mut file| {
                let mut held = Vec::new();
                file.read_to_end(&mut held).expect("its bytes");
                held
            });
        (fat.volume_label(), names.collect(), held)
    }

    /// Writes at `path` a raw GPT disk of 4 MiB whose one partition, of `kind`, is a FAT volume,
    /// and returns that partition's bytes.
    fn disk(path: &Path, kind: gpt::partition_types::Type) -> Range<u64> {
        let mut file = File::create_new(path).expect("the disk");
        file.set_len(4 * VOLUME).expect("its size");
        let table = gpt::GptConfig::new().writable(true);
        let mut table = table.create_from_device(&mut file, None).expect("a table");
        let id = table.add_partition("esp", 2 * VOLUME, kind, 0, None);
        let partition = table.partitions()[&id.expect("a partition")].clone();
        table.write().expect("the table");
        let sector = gpt::disk::LogicalBlockSize::Lb512;
        let start = partition.bytes_start(sector).expect("its start");
        let bytes = start..start + partition.bytes_len(sector).expect("its length");
        let slice =
            fscommon::StreamSlice::new(&mut file, bytes.start, bytes.end).expect("its bytes");
        fatfs::format_volume(slice, fatfs::FormatVolumeOptions::new()).expect("FAT");
        bytes
    }

    /// Writes `raw` compressed by zstd at `path`.
    fn compress(raw: &Path, path: &Path) -> io::Result<()> {
        zstd::stream::copy_encode(File::open(raw)?, File::create_new(path)?, 0)
    }

    // A compressed disk decompresses to its raw bytes, the ESP its partition table names as the
    // image's, and the image stamps the credential on that ESP.
    #[test]
    fn a_compressed_disk_decompresses_to_an_image_that_stamps() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let raw = dir.path().join("base.raw");
        let esp = disk(&raw, gpt::partition_types::EFI);
        let compressed = dir.path().join("base.raw.zst");
        compress(&raw, &compressed)?;
        let path = dir.path().join("image.raw");
        let image = Image::decompress(&compressed, Platform::Aarch64Linux, &path)?;
        assert_eq!(image.esp, esp);
        assert_eq!(std::fs::read(&path)?, std::fs::read(&raw)?);
        let credential = credential();
        let stamped = dir.path().join("disk.raw");
        image.stamp(&credential, &stamped)?;
        let held = read(&stamped, esp).2;
        assert_eq!(held.as_deref(), Some(&**credential.to_bytes()));
        Ok(())
    }

    // A disk whose partition table names no ESP is invalid data, and leaves no image.
    #[test]
    fn a_disk_without_an_esp_is_invalid_data() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let raw = dir.path().join("base.raw");
        disk(&raw, gpt::partition_types::LINUX_FS);
        let compressed = dir.path().join("base.raw.zst");
        compress(&raw, &compressed)?;
        let path = dir.path().join("image.raw");
        let refused = Image::decompress(&compressed, Platform::Aarch64Linux, &path);
        assert_eq!(
            refused.expect_err("no ESP").kind(),
            io::ErrorKind::InvalidData
        );
        assert!(!path.exists());
        Ok(())
    }

    // A volume is FAT labelled `locket`, readable by its owner alone, holding the host's
    // credential as its one file `locket`; a file already at its path is left.
    #[test]
    fn a_volume_carries_the_credential_under_its_label() {
        let credential = credential();
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("volume.raw");
        volume(&credential, &path).expect("the volume");
        let metadata = std::fs::metadata(&path).expect("its metadata");
        assert_eq!(metadata.len(), VOLUME);
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        let (label, names, held) = read(&path, 0..VOLUME);
        assert_eq!(label, "locket");
        assert_eq!(names, [Credential::<Host>::NAME]);
        assert_eq!(held.as_deref(), Some(&**credential.to_bytes()));
        let refused = volume(&credential, &path).expect_err("a file is at the path");
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    }

    // A stamped copy holds the credential on the ESP at the image's bounds; the image holds none,
    // and a file already at the copy's path is left.
    #[test]
    fn a_stamp_writes_the_credential_on_a_copy_of_the_esp() {
        let credential = credential();
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("image.raw");
        let esp = VOLUME..3 * VOLUME;
        let mut file = File::create_new(&path).expect("the image");
        file.set_len(4 * VOLUME).expect("its size");
        let slice = fscommon::StreamSlice::new(&mut file, esp.start, esp.end).expect("the ESP");
        fatfs::format_volume(slice, fatfs::FormatVolumeOptions::new()).expect("FAT");
        let image = Image {
            path,
            system: Platform::Aarch64Linux,
            esp: esp.clone(),
        };
        let disk = dir.path().join("disk.raw");
        image.stamp(&credential, &disk).expect("the disk");
        let held = read(&disk, esp.clone()).2;
        assert_eq!(held.as_deref(), Some(&**credential.to_bytes()));
        assert_eq!(read(&image.path, esp).2, None);
        let refused = image
            .stamp(&credential, &disk)
            .expect_err("a file is at the path");
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    }
}
