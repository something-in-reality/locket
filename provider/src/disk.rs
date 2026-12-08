//! The credential on a machine's disk: on the ESP of a raw GPT disk ([`stamp`]), or on a volume
//! of its own ([`volume`]), which a host whose disk holds none takes it from at its first boot.

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::ops::Range;

/// The name of the credential's file at the root of a FAT volume: on the ESP, which the image's
/// kernel reads as `/boot/locket`, and on a [`volume`].
pub const CREDENTIAL: &str = "locket";

/// The label of a volume that carries a credential, which a host's system finds it by.
pub const VOLUME_LABEL: &[u8; 11] = b"locket     ";

/// The size of a [`volume`]: a FAT12 volume with room for the one file.
pub const VOLUME: u64 = 1 << 20;

/// Writes `credential` as [`CREDENTIAL`] at the root of the ESP of `disk`, a raw GPT disk,
/// replacing any file of that name.
///
/// # Errors
///
/// Where `disk` fails to read or write, its partition table names no ESP, which is of kind
/// [`InvalidData`](io::ErrorKind::InvalidData), or the ESP is no FAT volume.
pub fn stamp<D: Read + Write + Seek + std::fmt::Debug>(disk: &mut D, credential: &[u8]) -> io::Result<()> {
    let esp = esp(disk)?;
    write(disk, esp, credential)
}

/// Returns a FAT volume of [`VOLUME`] bytes labelled [`VOLUME_LABEL`], holding `credential` at
/// its root as [`CREDENTIAL`].
///
/// # Errors
///
/// Where the volume fails to format or write.
pub fn volume(credential: &[u8]) -> io::Result<Vec<u8>> {
    let mut volume = Cursor::new(vec![0; VOLUME as usize]);
    let options = fatfs::FormatVolumeOptions::new().volume_label(*VOLUME_LABEL);
    fatfs::format_volume(&mut volume, options)?;
    write(&mut volume, 0..VOLUME, credential)?;
    Ok(volume.into_inner())
}

/// Returns the bytes of the ESP the partition table of `disk` names.
fn esp<D: Read + Write + Seek + std::fmt::Debug>(disk: &mut D) -> io::Result<Range<u64>> {
    let table = gpt::GptConfig::new().writable(false).open_from_device(&mut *disk);
    let table = table.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let sector = *table.logical_block_size();
    let esp = (table.partitions().values())
        .find(|partition| partition.part_type_guid == gpt::partition_types::EFI)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no ESP in the disk's partition table"))?;
    let start = esp.bytes_start(sector)?;
    Ok(start..start + esp.bytes_len(sector)?)
}

/// Writes `credential` as [`CREDENTIAL`] at the root of the FAT volume at `bytes` of `disk`.
fn write<D: Read + Write + Seek>(disk: &mut D, bytes: Range<u64>, credential: &[u8]) -> io::Result<()> {
    disk.seek(SeekFrom::Start(0))?;
    let volume = fscommon::StreamSlice::new(disk, bytes.start, bytes.end)?;
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new())?;
    {
        let mut file = fat.root_dir().create_file(CREDENTIAL)?;
        file.truncate()?;
        file.write_all(credential)?;
        file.flush()?;
    }
    fat.unmount()
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    /// The label of the FAT volume at `bytes` of `disk`, the names at its root, and the bytes
    /// of its credential, if any.
    fn read<D: Read + Write + Seek>(disk: D, bytes: Range<u64>) -> (String, Vec<String>, Option<Vec<u8>>) {
        let volume = fscommon::StreamSlice::new(disk, bytes.start, bytes.end).expect("its bytes");
        let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new()).expect("a FAT volume");
        let root = fat.root_dir();
        let names = root.iter().map(|entry| entry.expect("an entry").file_name()).collect();
        let held = root.open_file(CREDENTIAL).ok().map(|mut file| {
            let mut held = Vec::new();
            file.read_to_end(&mut held).expect("its bytes");
            held
        });
        (fat.volume_label(), names, held)
    }

    /// Writes a raw GPT disk of 4 MiB whose one partition, of `kind`, is a FAT volume, and
    /// returns it with that partition's bytes.
    fn disk(kind: gpt::partition_types::Type) -> (File, Range<u64>) {
        let mut file = tempfile::tempfile().expect("a disk");
        file.set_len(4 * VOLUME).expect("its size");
        let table = gpt::GptConfig::new().writable(true);
        let mut table = table.create_from_device(&mut file, None).expect("a table");
        let id = table.add_partition("esp", 2 * VOLUME, kind, 0, None);
        let partition = table.partitions()[&id.expect("a partition")].clone();
        table.write().expect("the table");
        let sector = gpt::disk::LogicalBlockSize::Lb512;
        let start = partition.bytes_start(sector).expect("its start");
        let bytes = start..start + partition.bytes_len(sector).expect("its length");
        let slice = fscommon::StreamSlice::new(&mut file, bytes.start, bytes.end).expect("its bytes");
        fatfs::format_volume(slice, fatfs::FormatVolumeOptions::new()).expect("FAT");
        (file, bytes)
    }

    // A stamp writes the credential at the root of the ESP the partition table names, replacing
    // the one it held.
    #[test]
    fn a_stamp_writes_the_credential_on_the_esp() {
        let (mut file, esp) = disk(gpt::partition_types::EFI);
        stamp(&mut file, b"first credential").expect("a stamp");
        stamp(&mut file, b"credential").expect("a stamp");
        let (_, names, held) = read(&mut file, esp);
        assert_eq!(names, [CREDENTIAL]);
        assert_eq!(held.as_deref(), Some(&b"credential"[..]));
    }

    // A disk whose partition table names no ESP is invalid data.
    #[test]
    fn a_disk_without_an_esp_is_invalid_data() {
        let (mut file, _) = disk(gpt::partition_types::LINUX_FS);
        let refused = stamp(&mut file, b"credential").expect_err("no ESP");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
    }

    // A volume is FAT labelled `locket`, holding the credential as its one file.
    #[test]
    fn a_volume_carries_the_credential_under_its_label() {
        let volume = volume(b"credential").expect("a volume");
        assert_eq!(volume.len() as u64, VOLUME);
        let (label, names, held) = read(Cursor::new(volume), 0..VOLUME);
        assert_eq!(label, "locket");
        assert_eq!(names, [CREDENTIAL]);
        assert_eq!(held.as_deref(), Some(&b"credential"[..]));
    }
}
