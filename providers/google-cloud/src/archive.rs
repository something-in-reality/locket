//! The archive from which Compute Engine imports a disk: `disk.raw`, of a whole number of GiB, in a gzipped
//! tar.
//!
//! The tar declares it as a sparse file of GNU's old format, the disk's bytes and then a hole, as `tar
//! --format=oldgnu -S` writes it, so the zeros up to a whole GiB are not written.

use std::io::{self, Write as _};

use flate2::Compression;
use flate2::write::GzEncoder;

const DISK: &str = "disk.raw";

/// The unit in which Compute Engine sizes a disk.
pub(crate) const GIB: u64 = 1 << 30;

const BLOCK: u64 = 512;

pub(crate) const MEDIA_TYPE: &str = "application/gzip";

/// An archive being written, whose compressed bytes are taken as they come.
pub(crate) struct Archive {
    encoder: GzEncoder<Vec<u8>>,
    /// The disk's bytes written so far.
    written: u64,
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
    pub(crate) fn new(size: u64) -> io::Result<Archive> {
        let real = size.div_ceil(GIB).max(1) * GIB;
        let mut header = tar::Header::new_gnu();
        header.set_path(DISK)?;
        header.set_size(size);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_entry_type(tar::EntryType::GNUSparse);
        let gnu = header
            .as_gnu_mut()
            .expect("a header created by `new_gnu` is GNU's");
        gnu.set_real_size(real);
        let [data, hole, ..] = &mut gnu.sparse;
        data.set_offset(0);
        data.set_length(size);
        hole.set_offset(real);
        hole.set_length(0);
        gnu.set_is_extended(false);
        header.set_cksum();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(header.as_bytes())?;
        Ok(Archive {
            encoder,
            written: 0,
            size,
        })
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.written + bytes.len() as u64 > self.size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the disk is larger than its declared size",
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

    pub(crate) fn take(&mut self, length: usize) -> Vec<u8> {
        let pending = self.encoder.get_mut();
        let rest = pending.split_off(length.min(pending.len()));
        std::mem::replace(pending, rest)
    }

    /// Ends the tar and the gzip, and returns the compressed bytes not yet taken.
    pub(crate) fn finish(mut self) -> io::Result<Vec<u8>> {
        if self.written < self.size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the disk is shorter than its declared size",
            ));
        }
        let padding = self.written.next_multiple_of(BLOCK) - self.written;
        let end = usize::try_from(padding + 2 * BLOCK).expect("under three blocks fit a usize");
        self.encoder.write_all(&vec![0; end])?;
        self.encoder.finish()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::path::Path;

    use super::*;

    #[test]
    fn an_archive_holds_the_disk_extended_with_zeros_to_whole_gib() {
        // Neither a whole block nor a whole GiB.
        let disk = [0xa5; 3000];
        let mut archive = Archive::new(3000).expect("a header");
        archive.write(&disk).expect("the disk's bytes");
        let bytes = archive.finish().expect("a whole disk");
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
        let mut entries = tar.entries().expect("a tar");
        let mut entry = entries.next().expect("an entry").expect("a tar's entry");
        assert_eq!(
            entry.path().expect("a path").as_ref(),
            Path::new("disk.raw")
        );
        assert_eq!(entry.size(), GIB);
        let mut head = [0; 3001];
        entry.read_exact(&mut head).expect("the disk's bytes");
        assert_eq!(head[..3000], disk);
        assert_eq!(head[3000], 0);
        let rest = io::copy(&mut entry, &mut io::sink()).expect("the hole");
        assert_eq!(rest, GIB - 3001);
    }
}
