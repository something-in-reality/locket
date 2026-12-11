//! The archive Compute Engine imports a disk from: the disk as `disk.raw`, a whole number of
//! GiB, in a gzipped tar of GNU format, written as the disk's bytes arrive.

use std::io::{self, Write as _};

use flate2::Compression;
use flate2::write::GzEncoder;

/// The file the tar holds the disk as, which Compute Engine requires.
const DISK: &str = "disk.raw";

/// A GiB, the unit Compute Engine sizes a disk in.
pub(crate) const GIB: u64 = 1 << 30;

/// A tar's block.
const BLOCK: usize = 512;

/// The media type of an archive.
pub(crate) const MEDIA_TYPE: &str = "application/gzip";

/// An archive being written: its compressed bytes are taken as they are written.
pub(crate) struct Archive {
    encoder: GzEncoder<Vec<u8>>,
    /// The disk's bytes written.
    written: u64,
    /// The disk's size in the archive: a whole number of GiB.
    size: u64,
}

impl std::fmt::Debug for Archive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archive")
            .field("written", &self.written)
            .field("size", &self.size)
            .finish()
    }
}

impl Archive {
    /// Begins the archive of a disk of `size` bytes, which it extends with zeros to whole GiB.
    pub(crate) fn new(size: u64) -> io::Result<Archive> {
        let size = size.div_ceil(GIB).max(1) * GIB;
        let mut header = tar::Header::new_gnu();
        header.set_path(DISK)?;
        header.set_size(size);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(header.as_bytes())?;
        Ok(Archive {
            encoder,
            written: 0,
            size,
        })
    }

    /// Writes the disk's next `bytes`.
    ///
    /// # Errors
    ///
    /// Where they pass the disk's size.
    pub(crate) fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.written + bytes.len() as u64 > self.size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the disk is larger than its stated size",
            ));
        }
        self.encoder.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }

    /// Returns the length of the compressed bytes not yet taken.
    pub(crate) fn pending(&self) -> usize {
        self.encoder.get_ref().len()
    }

    /// Takes the first `length` compressed bytes not yet taken.
    pub(crate) fn take(&mut self, length: usize) -> Vec<u8> {
        let pending = self.encoder.get_mut();
        let rest = pending.split_off(length.min(pending.len()));
        std::mem::replace(pending, rest)
    }

    /// Extends the disk with zeros to its size, ends the tar and the gzip, and returns the
    /// compressed bytes not yet taken.
    pub(crate) fn finish(mut self) -> io::Result<Vec<u8>> {
        let zeros = vec![0; 1 << 20];
        while self.written < self.size {
            let length = (self.size - self.written).min(zeros.len() as u64) as usize;
            self.write(&zeros[..length])?;
        }
        self.encoder.write_all(&[0; 2 * BLOCK])?;
        self.encoder.finish()
    }
}
