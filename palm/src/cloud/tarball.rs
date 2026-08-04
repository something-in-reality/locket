//! The shape a disk has to arrive in for a cloud to make an image of it: one
//! file named `disk.raw`, old-GNU tar, gzipped, and a raw size that is a whole
//! number of gigabytes. Every one of those is a hard requirement of the
//! import, and none of them is visible in the resulting image — a tarball that
//! gets any of them wrong is rejected on upload, not on boot.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::write::GzEncoder;

/// The name inside the tarball. Not a convention: the import reads this one
/// name and nothing else.
const RAW: &str = "disk.raw";

/// The unit a raw disk's size must be a whole number of. Assembly rounds to a
/// megabyte, so the last stretch is always padding.
pub const GIGABYTE: u64 = 1 << 30;

/// The largest image the import accepts.
const LIMIT_GB: u64 = 2048;

/// The whole gigabytes an image of `len` bytes of disk declares: the next one
/// up, which is what the padding fills. This is the number the lock records,
/// so the size travels as a resolution rather than as a file's length.
pub fn gigabytes(len: u64) -> Result<u64> {
    if len == 0 {
        bail!(
            "the disk is 0 bytes; an image is made from a disk with contents — run palm build \
             to write one"
        );
    }
    let size_gb = len.div_ceil(GIGABYTE);
    if size_gb > LIMIT_GB {
        bail!(
            "the disk declares {size_gb} GB; an image takes at most {LIMIT_GB} GB — shrink the \
             layout in cluster.toml, then run palm build"
        );
    }
    Ok(size_gb)
}

/// Write `raw` to `out` as the import's tarball, padded out to `size` — the
/// whole gigabytes the lock records, in bytes.
///
/// The padding is zeros past the end of the assembled disk, which leaves the
/// GPT's backup header short of the disk's end. That is the state every
/// cloud disk starts in — the boot disk is larger than the image — and it is
/// what the pool's first-boot grow exists to resolve.
pub fn write(raw: &Path, size: u64, out: &Path) -> Result<()> {
    let disk = File::open(raw).with_context(|| format!("reading {}", raw.display()))?;
    let len = disk
        .metadata()
        .with_context(|| format!("sizing {}", raw.display()))?
        .len();
    if len > size {
        bail!(
            "{} is {len} bytes and the image the lock names declares {size}; the disk has to \
             fit the size the lock records — run palm apply to re-resolve it",
            raw.display()
        );
    }

    let file = File::create(out).with_context(|| format!("creating {}", out.display()))?;
    let mut archive = tar::Builder::new(GzEncoder::new(file, Compression::default()));

    let mut header = tar::Header::new_gnu();
    header.set_path(RAW)?;
    header.set_size(size);
    header.set_mode(0o644);
    // One disk assembles to one tarball: nothing about when it was written
    // may reach the bytes.
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();

    let padding = io::repeat(0).take(size - len);
    archive
        .append(&header, disk.chain(padding))
        .with_context(|| format!("writing {}", out.display()))?;
    archive
        .into_inner()
        .and_then(GzEncoder::finish)
        .with_context(|| format!("finishing {}", out.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use flate2::read::GzDecoder;

    use super::*;

    /// The one arithmetic the import cares about, against the real unit.
    #[test]
    fn a_disk_declares_the_next_whole_gigabyte() {
        assert_eq!(gigabytes(1).unwrap(), 1);
        assert_eq!(gigabytes(GIGABYTE).unwrap(), 1);
        assert_eq!(gigabytes(GIGABYTE + 1).unwrap(), 2);
        assert_eq!(gigabytes(3 * GIGABYTE - 1).unwrap(), 3);
        assert!(gigabytes(0).is_err());
        assert!(gigabytes(LIMIT_GB * GIGABYTE + 1).is_err());
    }

    fn tarball(disk: &[u8], size: u64) -> tempfile::NamedTempFile {
        let mut raw = tempfile::NamedTempFile::new().unwrap();
        raw.write_all(disk).unwrap();
        raw.flush().unwrap();
        let out = tempfile::NamedTempFile::new().unwrap();
        write(raw.path(), size, out.path()).unwrap();
        out
    }

    /// Read the artifact back the way the import does: gzip, old GNU tar, one
    /// entry called `disk.raw`, and the padded size both declared and
    /// delivered.
    #[test]
    fn the_tarball_is_what_the_import_reads() {
        let out = tarball(b"a disk", 4096);

        let mut magic = [0u8; 2];
        File::open(out.path())
            .unwrap()
            .read_exact(&mut magic)
            .unwrap();
        assert_eq!(magic, [0x1f, 0x8b], "gzip");

        // The format flag itself, off the bytes: old GNU is `ustar` with two
        // spaces where POSIX writes a NUL and a version.
        let mut header = [0u8; 512];
        GzDecoder::new(File::open(out.path()).unwrap())
            .read_exact(&mut header)
            .unwrap();
        assert_eq!(&header[257..265], b"ustar  \0");

        let mut archive = tar::Archive::new(GzDecoder::new(File::open(out.path()).unwrap()));
        let mut entries = archive.entries().unwrap();
        let mut entry = entries.next().expect("one entry").unwrap();
        assert_eq!(entry.path().unwrap().as_ref(), Path::new(RAW));
        assert_eq!(entry.header().size().unwrap(), 4096);
        assert!(entry.header().as_gnu().is_some());
        assert_eq!(io::copy(&mut entry, &mut io::sink()).unwrap(), 4096);
        assert!(entries.next().is_none(), "the tarball holds one file");
    }

    #[test]
    fn a_disk_larger_than_its_declared_size_is_refused() {
        let mut raw = tempfile::NamedTempFile::new().unwrap();
        raw.write_all(&[0u8; 64]).unwrap();
        raw.flush().unwrap();
        let out = tempfile::NamedTempFile::new().unwrap();
        assert!(write(raw.path(), 32, out.path()).is_err());
    }
}
