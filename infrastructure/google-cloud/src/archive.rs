//! The archive from which Compute Engine imports a disk: the disk as `disk.raw`, sized to a whole
//! number of GiB, in a gzipped tar in GNU's old sparse format, written as the disk's bytes arrive.
//!
//! The tar declares `disk.raw` as a sparse file that contains the disk's bytes followed by a hole
//! up to a whole GiB, as `tar --format=oldgnu -S` writes it; the zeros of the hole are not
//! written.

use std::io::{self, Write as _};

use flate2::Compression;
use flate2::write::GzEncoder;

/// The name of the file in the tar that contains the disk, as Compute Engine requires.
const DISK: &str = "disk.raw";

/// A GiB, the unit Compute Engine sizes a disk in.
pub(crate) const GIB: u64 = 1 << 30;

/// The size of a tar block.
const BLOCK: u64 = 512;

/// The media type of an archive.
pub(crate) const MEDIA_TYPE: &str = "application/gzip";

/// An archive being written. Its compressed bytes are taken as they are written.
pub(crate) struct Archive {
    encoder: GzEncoder<Vec<u8>>,
    /// The number of the disk's bytes written so far.
    written: u64,
    /// The disk's declared size.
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
    /// Begins the archive of a disk of `size` bytes, declared as a sparse file of `size` bytes
    /// followed by a hole up to a whole GiB.
    ///
    /// The header is a GNU header of entry type `S`. Its `size` is `size`, its `realsize` is
    /// `size` rounded up to a whole GiB, and its sparse map is `(0, size)` and `(realsize, 0)`.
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

    /// Writes the disk's next `bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::InvalidData`] if the bytes exceed the disk's declared size.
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

    /// Takes the first `length` compressed bytes not yet taken.
    pub(crate) fn take(&mut self, length: usize) -> Vec<u8> {
        let pending = self.encoder.get_mut();
        let rest = pending.split_off(length.min(pending.len()));
        std::mem::replace(pending, rest)
    }

    /// Pads the disk's bytes to a tar block, ends the tar and the gzip, and returns the
    /// compressed bytes not yet taken.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::UnexpectedEof`] if the disk is shorter than its declared size.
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

    use super::*;

    /// A disk of 3000 non-zero bytes, which is neither a whole block nor a whole GiB.
    const BYTES: [u8; 3000] = [0xa5; 3000];

    /// Returns the archive of `disk`.
    fn archive(disk: &[u8]) -> Vec<u8> {
        let mut archive = Archive::new(disk.len() as u64).expect("a header");
        archive.write(disk).expect("the disk's bytes");
        archive.finish().expect("a whole disk")
    }

    #[test]
    fn an_archive_holds_the_disk_extended_with_zeros_to_whole_gib() {
        let bytes = archive(&BYTES);
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
        let mut entries = tar.entries().expect("a tar");
        let mut entry = entries.next().expect("an entry").expect("a tar's entry");
        assert_eq!(
            entry.path().expect("a path").as_ref(),
            std::path::Path::new("disk.raw")
        );
        assert_eq!(entry.size(), GIB);
        let mut head = [0; 3001];
        entry.read_exact(&mut head).expect("the disk's bytes");
        assert_eq!(head[..3000], [0xa5; 3000]);
        assert_eq!(head[3000], 0);
        let hole = io::copy(&mut entry.by_ref().take(GIB - 3002), &mut io::sink());
        assert_eq!(hole.expect("the hole"), GIB - 3002);
        let mut rest = Vec::new();
        entry.read_to_end(&mut rest).expect("the last byte");
        assert_eq!(rest, [0]);
    }

    #[test]
    fn an_archive_writes_no_padding() {
        let length = archive(&BYTES).len();
        assert!(length < 64 * 1024, "{length} bytes");
    }

    #[test]
    fn a_disk_larger_than_its_declared_size_is_refused() {
        let mut archive = Archive::new(2999).expect("a header");
        let refused = archive.write(&BYTES).map_err(|error| error.kind());
        assert_eq!(refused, Err(io::ErrorKind::InvalidData));
    }

    #[test]
    fn a_disk_shorter_than_its_declared_size_is_refused() {
        let mut archive = Archive::new(3001).expect("a header");
        archive
            .write(&BYTES)
            .expect("bytes within the declared size");
        let refused = archive.finish().map_err(|error| error.kind());
        assert_eq!(refused, Err(io::ErrorKind::UnexpectedEof));
    }
}
