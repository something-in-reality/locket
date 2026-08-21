//! The disk itself: where the layout's partitions land on a file, and the
//! table that names them. Sizes, labels and types are read from the layout
//! and translated: repart's spelling going in, the GPT the firmware reads
//! coming out.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};

use std::os::unix::fs::FileExt;

use fs_err::File;
use gpt::{GptConfig, disk::LogicalBlockSize, mbr::ProtectiveMBR, partition_types};
use uuid::Uuid;

use protocol::Partition;

use crate::error::{Error, Result};

/// The logical block every offset in the table counts.
const SECTOR: u64 = 512;

/// Where the first partition begins and every one after it starts: the
/// conventional 1 MiB, which no drive's erase block outgrows.
const ALIGNMENT: u64 = 1 << 20;

/// The blocks the backup table needs at the end of the disk: its header and
/// its 128 entries.
const BACKUP: u64 = 33 * SECTOR;

/// Every GUID on a belmont disk derives under this name (RFC 9562 v5).
const NAMESPACE: Uuid = Uuid::from_bytes([
    0x01, 0x2b, 0xe1, 0x30, 0x6e, 0x74, 0x51, 0x2a, 0x9c, 0x35, 0x8f, 0x0d, 0x1a, 0x4b, 0x77, 0x0e,
]);

/// One of the layout's partitions, and the bytes of the disk it occupies.
#[derive(Debug)]
pub(super) struct Placed<'a> {
    pub section: &'a Partition,
    pub start: u64,
    pub size: u64,
}

/// Lays the sized partitions out in the order given, each aligned, and
/// returns them with the size of the disk that holds them, the backup table's
/// room included.
pub(super) fn place<'a>(sized: &[(&'a Partition, u64)]) -> (Vec<Placed<'a>>, u64) {
    let mut at = ALIGNMENT;
    let placed = sized
        .iter()
        .map(|(section, size)| {
            let placed = Placed {
                section,
                start: at,
                size: aligned(*size),
            };
            at += placed.size;
            placed
        })
        .collect();
    (placed, at + aligned(BACKUP))
}

/// Writes the protective MBR and both partition tables.
///
/// `host` is the machine the disk is for: every GUID derives from it, so one
/// host assembled twice is one image and a content-addressed name names one
/// thing. systemd-repart derives its own from a seed for the same reason.
pub(super) fn table(file: &File, host: &str, placed: &[Placed<'_>]) -> Result<()> {
    let blocks = file.metadata()?.len() / SECTOR;
    let mut device = file;
    ProtectiveMBR::with_lb_size(u32::try_from(blocks - 1).unwrap_or(u32::MAX))
        .overwrite_lba0(&mut device)
        .map_err(Error::assembly("writing the protective mbr"))?;

    let entries = placed
        .iter()
        .enumerate()
        .map(|(index, part)| {
            Ok((
                u32::try_from(index + 1).expect("a layout holds few partitions"),
                gpt::partition::Partition {
                    part_type_guid: kind(&part.section.r#type)?,
                    part_guid: guid(host, part.section.label.as_str()),
                    first_lba: part.start / SECTOR,
                    last_lba: (part.start + part.size) / SECTOR - 1,
                    flags: 0,
                    name: part.section.label.to_string(),
                },
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;

    let mut disk = GptConfig::default()
        .writable(true)
        .logical_block_size(LogicalBlockSize::Lb512)
        .create_from_device(file, Some(guid(host, "disk")))
        .map_err(Error::assembly("opening the disk"))?;
    disk.update_partitions(entries)
        .map_err(Error::assembly("laying the partition table"))?;
    disk.write()
        .map_err(Error::assembly("writing the partition table"))?;
    Ok(())
}

/// Returns a repart size in bytes, read in systemd's spelling: `1G` is
/// 1024³ bytes.
pub(super) fn bytes(size: &str) -> Result<u64> {
    let refused = || {
        Error::declared(format!(
            "expected a repart size such as `4096`, `512M` or `1G`, found `{size}`"
        ))
    };
    let scale = |unit: char| match unit.to_ascii_uppercase() {
        'B' => Some(1),
        'K' => Some(1u64 << 10),
        'M' => Some(1 << 20),
        'G' => Some(1 << 30),
        'T' => Some(1 << 40),
        _ => None,
    };
    let (count, scale) = match size.chars().next_back() {
        Some(unit) if unit.is_ascii_alphabetic() => {
            (&size[..size.len() - 1], scale(unit).ok_or_else(refused)?)
        }
        _ => (size, 1),
    };
    count
        .parse::<u64>()
        .ok()
        .and_then(|count| count.checked_mul(scale))
        .ok_or_else(refused)
}

/// A window on the disk: one partition's bytes, addressed from zero and
/// bounded, so a filesystem written into it cannot reach past its partition.
#[derive(Debug)]
pub(super) struct Region<'a> {
    file: &'a std::fs::File,
    start: u64,
    size: u64,
    at: u64,
}

impl<'a> Region<'a> {
    /// Returns the window of `size` bytes starting at `start` of `file`.
    ///
    /// The handle is the raw one: a region is addressed positionally, so a
    /// refusal here names an offset and never a path.
    pub(super) fn new(file: &'a std::fs::File, start: u64, size: u64) -> Self {
        Region {
            file,
            start,
            size,
            at: 0,
        }
    }

    /// Returns the bytes left between the cursor and the end of the window.
    fn room(&self) -> usize {
        usize::try_from(self.size.saturating_sub(self.at)).unwrap_or(usize::MAX)
    }
}

impl Read for Region<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let room = self.room().min(buf.len());
        let read = self.file.read_at(&mut buf[..room], self.start + self.at)?;
        self.at += read as u64;
        Ok(read)
    }
}

impl Write for Region<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let room = self.room().min(buf.len());
        if room == 0 && !buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "the partition has no room left",
            ));
        }
        let written = self.file.write_at(&buf[..room], self.start + self.at)?;
        self.at += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Region<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => i128::from(at),
            SeekFrom::End(from) => i128::from(self.size) + i128::from(from),
            SeekFrom::Current(from) => i128::from(self.at) + i128::from(from),
        };
        self.at = u64::try_from(at).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "seeking outside the partition")
        })?;
        Ok(self.at)
    }
}

/// Returns `bytes` rounded up to the next alignment boundary.
fn aligned(bytes: u64) -> u64 {
    bytes.div_ceil(ALIGNMENT) * ALIGNMENT
}

/// Returns repart's type `name` as the type GUID the firmware reads.
fn kind(name: &str) -> Result<partition_types::Type> {
    Ok(match name {
        "esp" => partition_types::EFI,
        "linux-generic" => partition_types::LINUX_FS,
        other => {
            return Err(Error::declared(format!(
                "expected the partition type `esp` or `linux-generic`, found `{other}`"
            )));
        }
    })
}

/// Returns the GUID `part` of `host` derives to (RFC 9562 v5).
fn guid(host: &str, part: &str) -> Uuid {
    Uuid::new_v5(&NAMESPACE, format!("{host}/{part}").as_bytes())
}

#[cfg(test)]
mod tests {
    use protocol::{Format, Label};

    use super::*;

    // Returns a layout section carrying `label`.
    fn section(label: Label) -> Partition {
        Partition {
            r#type: "linux-generic".into(),
            format: Format::Ext4,
            label,
            size_min_bytes: None,
            size_max_bytes: None,
            make_directories: Vec::new(),
        }
    }

    #[test]
    fn repart_size_is_read_the_way_systemd_writes_it() {
        assert_eq!(bytes("1G").unwrap(), 1 << 30);
        assert_eq!(bytes("512M").unwrap(), 512 << 20);
        assert_eq!(bytes("4096").unwrap(), 4096);
        assert_eq!(bytes("1B").unwrap(), 1);
        for refused in ["", "1Gi", "big", "-1M", "18446744073709551615T"] {
            assert!(bytes(refused).is_err(), "{refused} should be refused");
        }
    }

    #[test]
    fn partitions_are_aligned_and_the_backup_table_fits_beyond_them() {
        let (esp, pool) = (section(Label::Esp), section(Label::Pool));
        let (placed, total) = place(&[(&esp, 3), (&pool, ALIGNMENT + 1)]);
        assert_eq!(placed[0].start, ALIGNMENT);
        assert_eq!(placed[0].size, ALIGNMENT);
        assert_eq!(placed[1].start, 2 * ALIGNMENT);
        assert_eq!(placed[1].size, 2 * ALIGNMENT);
        assert_eq!(total, 5 * ALIGNMENT);
        assert!(total - (placed[1].start + placed[1].size) >= BACKUP);
    }

    // A GUID is a function of the host and the partition and of nothing else.
    // That property lets an image's name be its content.
    #[test]
    fn guid_is_the_host_and_the_partition() {
        assert_eq!(guid("dev/dev-3", "esp"), guid("dev/dev-3", "esp"));
        assert_ne!(guid("dev/dev-3", "esp"), guid("dev/dev-3", "pool"));
        assert_ne!(guid("dev/dev-3", "esp"), guid("dev/dev-4", "esp"));
        assert_ne!(guid("dev/dev-3", "esp"), guid("prod/dev-3", "esp"));
    }

    #[test]
    fn two_types_the_layout_names_are_the_two_the_firmware_reads() {
        assert_eq!(kind("esp").unwrap(), partition_types::EFI);
        assert_eq!(kind("linux-generic").unwrap(), partition_types::LINUX_FS);
        assert!(kind("swap").is_err());
    }
}
