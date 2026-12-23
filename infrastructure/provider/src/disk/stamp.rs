//! A host's credential on its machine's disk: `loader/credentials/locket.cred` on the ESP, which systemd
//! reads as the credential `locket`. A person who sets up a machine themselves installs the same file.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::ops::Range;

use gpt::disk::LogicalBlockSize;

const DIRECTORIES: [&str; 2] = ["loader", "credentials"];

const FILE: &str = "locket.cred";

const SECTOR: LogicalBlockSize = LogicalBlockSize::Lb512;

/// The bytes of a disk at an offset.
pub type Run = (u64, Vec<u8>);

/// Writes a credential on the ESP of a raw GPT disk as its bytes pass. What comes before the partition
/// table is stored until that says where the ESP is, and the ESP until it is whole.
#[derive(Debug)]
pub(super) struct Stamp {
    credential: Vec<u8>,
    taken: u64,
    /// The bytes taken before the partition table names the ESP.
    head: Vec<u8>,
    /// Where the ESP is, once the partition table names it.
    esp: Option<Range<u64>>,
    /// The ESP's bytes.
    buffered: Blocks,
}

impl Stamp {
    pub(super) fn new(credential: &[u8]) -> Stamp {
        Stamp {
            credential: credential.to_vec(),
            taken: 0,
            head: Vec::new(),
            esp: None,
            buffered: Blocks::default(),
        }
    }

    /// Takes the disk's next `bytes`, and returns the runs that pass, in the disk's order.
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

    pub(super) fn finish(&self) -> io::Result<()> {
        match &self.esp {
            Some(esp) if self.taken >= esp.end => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "disk ends before its ESP",
            )),
        }
    }

    /// Returns those of `bytes`, at `start`, that are outside the ESP, and the ESP once they complete it.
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

/// Returns the range of the ESP, or `None` if `head`, the disk's first bytes, does not hold the whole
/// partition table yet.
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

const BLOCK: u64 = 64 << 10;

/// A volume's bytes in blocks. One only ever written with zeros is not stored.
#[derive(Debug, Default)]
struct Blocks {
    blocks: BTreeMap<u64, Vec<u8>>,
    len: u64,
    position: u64,
}

impl Blocks {
    fn new(len: u64) -> Blocks {
        Blocks {
            len,
            ..Blocks::default()
        }
    }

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

    /// Returns each stored block, at `start` plus its offset in the volume.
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
