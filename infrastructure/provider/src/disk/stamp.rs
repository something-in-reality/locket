//! A host's credential on its machine's disk: the file `loader/credentials/locket.cred` on the ESP,
//! which systemd reads as the credential `locket` and the host's unit loads. [`Stamp`] writes it as
//! the disk's bytes pass; a person who sets up a machine themselves installs the same file.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::ops::Range;

use gpt::disk::LogicalBlockSize;

/// The directories of the ESP that hold the credential, from its root.
const DIRECTORIES: [&str; 2] = ["loader", "credentials"];

/// The name of the credential's file in [`DIRECTORIES`]: systemd's credential `locket`.
const FILE: &str = "locket.cred";

/// The sector a disk's partition table is laid out in.
const SECTOR: LogicalBlockSize = LogicalBlockSize::Lb512;

/// The bytes of a disk at an offset.
pub type Run = (u64, Vec<u8>);

/// A raw GPT disk's bytes in order, with a credential written at [`FILE`] in [`DIRECTORIES`] of
/// its ESP as they pass.
///
/// Bytes before the partition table that locates the ESP are buffered until the table arrives.
/// The ESP's bytes are buffered as they arrive, without its blocks of zeros, until the ESP is
/// complete; then the credential is written into them, replacing any file at its path, and they
/// are returned, still without the blocks of zeros. Every other byte is returned as it arrives.
/// The runs are returned in the disk's order.
#[derive(Debug)]
pub(super) struct Stamp {
    credential: Vec<u8>,
    /// The bytes taken.
    taken: u64,
    /// The bytes taken before the partition table names the ESP.
    head: Vec<u8>,
    /// Where the ESP is, once the partition table names it.
    esp: Option<Range<u64>>,
    /// The ESP's bytes taken.
    buffered: Blocks,
}

impl Stamp {
    /// Returns the stamp of `credential`.
    pub(super) fn new(credential: &[u8]) -> Stamp {
        Stamp {
            credential: credential.to_vec(),
            taken: 0,
            head: Vec::new(),
            esp: None,
            buffered: Blocks::default(),
        }
    }

    /// Takes the disk's next `bytes`, and returns the runs of the disk that pass.
    ///
    /// # Errors
    ///
    /// Of kind [`InvalidData`](io::ErrorKind::InvalidData) where the partition table names no
    /// ESP; and where the ESP is no FAT volume.
    pub(super) fn take(&mut self, bytes: &[u8]) -> io::Result<Vec<Run>> {
        let start = self.taken;
        self.taken += bytes.len() as u64;
        if self.esp.is_some() {
            return self.pass(start, bytes);
        }
        self.head.extend_from_slice(bytes);
        match esp(&self.head)? {
            None => Ok(Vec::new()),
            Some(esp) => {
                self.buffered = Blocks::new(esp.end - esp.start);
                self.esp = Some(esp);
                let head = std::mem::take(&mut self.head);
                self.pass(0, &head)
            }
        }
    }

    /// Checks that the disk may end here.
    ///
    /// # Errors
    ///
    /// Of kind [`InvalidData`](io::ErrorKind::InvalidData) where it ends before its ESP does.
    pub(super) fn finish(&self) -> io::Result<()> {
        match &self.esp {
            Some(esp) if self.taken >= esp.end => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "disk ends before its ESP",
            )),
        }
    }

    /// Returns the runs of `bytes`, at `start`, that pass: those outside the ESP, and the ESP
    /// stamped once these complete it.
    fn pass(&mut self, start: u64, bytes: &[u8]) -> io::Result<Vec<Run>> {
        let esp = self
            .esp
            .clone()
            .expect("the ESP is named before bytes pass");
        let end = start + bytes.len() as u64;
        let slice = |from: u64, to: u64| &bytes[(from - start) as usize..(to - start) as usize];
        let mut runs = Vec::new();
        if start < esp.start {
            let to = end.min(esp.start);
            runs.push((start, slice(start, to).to_vec()));
        }
        let (from, to) = (start.max(esp.start), end.min(esp.end));
        if from < to {
            self.buffered.put(from - esp.start, slice(from, to));
            if to == esp.end {
                let mut buffered = std::mem::take(&mut self.buffered);
                write(&mut buffered, &self.credential)?;
                runs.extend(buffered.runs(esp.start));
            }
        }
        if end > esp.end {
            let from = start.max(esp.end);
            runs.push((from, slice(from, end).to_vec()));
        }
        Ok(runs)
    }
}

/// Returns the range of the ESP in the partition table at the start of a disk, or `None` if
/// `head`, the disk's first bytes, does not yet contain the table.
fn esp(head: &[u8]) -> io::Result<Option<Range<u64>>> {
    let sector = u64::from(SECTOR);
    if (head.len() as u64) < 2 * sector {
        return Ok(None);
    }
    let invalid = |error: &dyn std::fmt::Display| {
        io::Error::new(io::ErrorKind::InvalidData, error.to_string())
    };
    let mut table = Cursor::new(head);
    let header = gpt::header::read_header_from_arbitrary_device(&mut table, SECTOR)
        .map_err(|error| invalid(&error))?;
    let entries = u64::from(header.num_parts) * u64::from(header.part_size);
    if (head.len() as u64) < header.part_start * sector + entries {
        return Ok(None);
    }
    let partitions = gpt::partition::file_read_partitions(&mut table, &header, SECTOR)
        .map_err(|error| invalid(&error))?;
    let esp = (partitions.values())
        .find(|partition| partition.part_type_guid == gpt::partition_types::EFI)
        .ok_or_else(|| invalid(&"no ESP in the disk's partition table"))?;
    let start = esp.bytes_start(SECTOR).map_err(|error| invalid(&error))?;
    let len = esp.bytes_len(SECTOR).map_err(|error| invalid(&error))?;
    Ok(Some(start..start + len))
}

/// Writes `credential` at [`FILE`] in [`DIRECTORIES`] of the FAT volume `volume`, making its
/// directories and replacing any file at its path.
fn write<V: Read + Write + Seek>(volume: &mut V, credential: &[u8]) -> io::Result<()> {
    volume.seek(SeekFrom::Start(0))?;
    let fat = fatfs::FileSystem::new(&mut *volume, fatfs::FsOptions::new())?;
    {
        let mut directory = fat.root_dir();
        for name in DIRECTORIES {
            directory = directory.create_dir(name)?;
        }
        let mut file = directory.create_file(FILE)?;
        file.truncate()?;
        file.write_all(credential)?;
        file.flush()?;
    }
    fat.unmount()
}

/// The size of a block of [`Blocks`].
const BLOCK: u64 = 64 << 10;

/// A volume's bytes in blocks of [`BLOCK`] bytes. A block only ever written with zeros is not
/// stored, and reads as zeros.
#[derive(Debug, Default)]
struct Blocks {
    blocks: BTreeMap<u64, Vec<u8>>,
    len: u64,
    position: u64,
}

impl Blocks {
    /// Returns a volume of `len` bytes of zeros.
    fn new(len: u64) -> Blocks {
        Blocks {
            len,
            ..Blocks::default()
        }
    }

    /// Writes `bytes` at `offset`.
    fn put(&mut self, offset: u64, mut bytes: &[u8]) {
        let mut at = offset;
        while !bytes.is_empty() {
            let (index, within) = (at / BLOCK, (at % BLOCK) as usize);
            let length = bytes.len().min(BLOCK as usize - within);
            let (written, rest) = bytes.split_at(length);
            let zeros = written.iter().all(|&byte| byte == 0);
            if !zeros || self.blocks.contains_key(&index) {
                let block = (self.blocks.entry(index)).or_insert_with(|| vec![0; BLOCK as usize]);
                block[within..within + length].copy_from_slice(written);
            }
            at += length as u64;
            bytes = rest;
        }
    }

    /// Returns each stored block, at `start` plus its offset in the volume, truncated to the
    /// volume's length.
    fn runs(self, start: u64) -> Vec<Run> {
        let len = self.len;
        let runs = self.blocks.into_iter().map(|(index, mut block)| {
            let at = index * BLOCK;
            block.truncate((len - at).min(BLOCK) as usize);
            (start + at, block)
        });
        runs.collect()
    }
}

impl Read for Blocks {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (index, within) = (self.position / BLOCK, self.position % BLOCK);
        let left = self.len.saturating_sub(self.position).min(BLOCK - within);
        let length = (buf.len() as u64).min(left) as usize;
        let within = within as usize;
        match self.blocks.get(&index) {
            Some(block) => buf[..length].copy_from_slice(&block[within..within + length]),
            None => buf[..length].fill(0),
        }
        self.position += length as u64;
        Ok(length)
    }
}

impl Write for Blocks {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let length = (buf.len() as u64).min(self.len.saturating_sub(self.position)) as usize;
        if length == 0 && !buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write past the end of the volume",
            ));
        }
        self.put(self.position, &buf[..length]);
        self.position += length as u64;
        Ok(length)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Blocks {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(offset) => self.len.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        self.position = position.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start of the volume",
            )
        })?;
        Ok(self.position)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The credential's file on the ESP, from its root.
    const CREDENTIAL: &str = "loader/credentials/locket.cred";

    /// The size of a test's disk.
    const DISK: u64 = 4 << 20;

    /// Returns the names at the root of the FAT volume `volume`, and the bytes at
    /// [`CREDENTIAL`], if any.
    pub(in super::super) fn read<V: Read + Write + Seek>(
        volume: V,
    ) -> (Vec<String>, Option<Vec<u8>>) {
        let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new()).expect("a FAT volume");
        let root = fat.root_dir();
        let mut names: Vec<String> = (root.iter())
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        names.sort();
        let credential = root.open_file(CREDENTIAL).ok().map(|mut file| {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).expect("its bytes");
            bytes
        });
        (names, credential)
    }

    /// Returns a raw GPT disk of [`DISK`] bytes whose one partition, of `kind`, is a FAT volume
    /// holding a file `old` and the credential `stale`, and that partition's bytes.
    pub(in super::super) fn disk(kind: gpt::partition_types::Type) -> (Vec<u8>, Range<u64>) {
        let mut disk = Cursor::new(vec![0; DISK as usize]);
        let table = gpt::GptConfig::new().writable(true);
        let mut table = table.create_from_device(&mut disk, None).expect("a table");
        let id = table.add_partition("esp", 2 << 20, kind, 0, None);
        let partition = table.partitions()[&id.expect("a partition")].clone();
        table.write().expect("the table");
        let start = partition.bytes_start(SECTOR).expect("its start");
        let bytes = start..start + partition.bytes_len(SECTOR).expect("its length");
        let mut disk = disk.into_inner();
        let mut esp = Cursor::new(disk[bytes.start as usize..bytes.end as usize].to_vec());
        fatfs::format_volume(&mut esp, fatfs::FormatVolumeOptions::new()).expect("FAT");
        {
            let fat = fatfs::FileSystem::new(&mut esp, fatfs::FsOptions::new()).expect("FAT");
            let mut old = fat.root_dir().create_file("old").expect("a file");
            old.write_all(b"old").expect("written");
            drop(old);
            fat.unmount().expect("unmounted");
        }
        write(&mut esp, b"stale credential").expect("a credential");
        disk[bytes.start as usize..bytes.end as usize].copy_from_slice(&esp.into_inner());
        (disk, bytes)
    }

    /// Returns `disk` as it is after its bytes pass a stamp of `credential` in pieces of `piece`,
    /// over a disk of zeros, each run after the last.
    fn stamped(disk: &[u8], piece: usize, credential: &[u8]) -> io::Result<Vec<u8>> {
        let mut stamp = Stamp::new(credential);
        let mut written = vec![0; disk.len()];
        let mut end = 0;
        for bytes in disk.chunks(piece) {
            for (at, run) in stamp.take(bytes)? {
                assert!(at >= end, "a run at {at} before the last's end, {end}");
                end = at + run.len() as u64;
                written[at as usize..end as usize].copy_from_slice(&run);
            }
        }
        stamp.finish()?;
        Ok(written)
    }

    #[test]
    fn a_stamp_writes_the_credential_on_the_esp_as_the_disk_passes() {
        let (disk, esp) = disk(gpt::partition_types::EFI);
        for piece in [1000, 1 << 16, DISK as usize] {
            let written = stamped(&disk, piece, b"credential").expect("a stamp");
            assert_eq!(written[..esp.start as usize], disk[..esp.start as usize]);
            assert_eq!(written[esp.end as usize..], disk[esp.end as usize..]);
            let volume = Cursor::new(written[esp.start as usize..esp.end as usize].to_vec());
            let (names, credential) = read(volume);
            assert_eq!(names, ["loader", "old"]);
            assert_eq!(credential.as_deref(), Some(&b"credential"[..]));
        }
    }

    #[test]
    fn a_disk_without_a_whole_esp_is_invalid_data() {
        let (disk, esp) = disk(gpt::partition_types::LINUX_FS);
        let refused = stamped(&disk, 1 << 16, b"credential").expect_err("no ESP");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
        let (disk, _) = self::disk(gpt::partition_types::EFI);
        let short = &disk[..(esp.end - 1) as usize];
        let refused = stamped(short, 1 << 16, b"credential").expect_err("a short disk");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn blocks_hold_what_is_written_and_read_zeros_elsewhere() {
        let mut blocks = Blocks::new(3 * BLOCK + 5);
        blocks.put(BLOCK - 2, &[1, 2, 3, 4]);
        blocks.put(2 * BLOCK, &[0; 10]);
        assert_eq!(blocks.blocks.keys().copied().collect::<Vec<_>>(), [0, 1]);
        let mut read = Vec::new();
        blocks.seek(SeekFrom::Start(0)).expect("a seek");
        blocks.read_to_end(&mut read).expect("read");
        assert_eq!(read.len() as u64, 3 * BLOCK + 5);
        assert_eq!(
            read[(BLOCK - 2) as usize..(BLOCK + 2) as usize],
            [1, 2, 3, 4]
        );
        assert!(read[(BLOCK + 2) as usize..].iter().all(|&byte| byte == 0));
        let runs = blocks.runs(100);
        assert_eq!(
            runs.iter().map(|(at, _)| *at).collect::<Vec<_>>(),
            [100, 100 + BLOCK]
        );
    }
}
