//! The pool: the partition that holds everything a reboot keeps, and — for a
//! host born before its cluster can serve it — the closure it converges into.
//!
//! The machine looks for the closure's store paths under `/nix/store` and the
//! directories the layout has repart make. What arrives here is exactly that,
//! as a finished filesystem: a closure is realised by nix and its store paths
//! are root-owned, so the filesystem carrying them is made where they are.
//! Assembly places those bytes and authors none of them.
//!
//! With no closure to ship there is no partition at all — first boot
//! instantiates one from the same layout, which is repart's whole job.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::disk::Region;

/// The ext superblock's magic, at the offset every ext filesystem carries it.
const MAGIC: (u64, [u8; 2]) = (0x438, [0x53, 0xef]);

/// The size of the filesystem at `path`, refused unless it is the filesystem
/// the layout declares: a store path or a tarball handed over instead is a
/// machine that mounts nothing, discovered at first boot.
pub fn size(path: &Path, format: &str) -> Result<u64> {
    if format != "ext4" {
        bail!("the layout formats the pool `{format}`, and assembly places ext4");
    }
    let file = File::open(path).with_context(|| format!("opening the pool {}", path.display()))?;
    let mut magic = [0u8; 2];
    file.read_exact_at(&mut magic, MAGIC.0)
        .with_context(|| format!("reading the pool {}", path.display()))?;
    if magic != MAGIC.1 {
        bail!(
            "{} is no ext4 filesystem — the pool arrives whole from the build that \
             realised the closure",
            path.display()
        );
    }
    Ok(file.metadata().context("measuring the pool")?.len())
}

/// Copy the filesystem into its partition, byte for byte.
pub fn write(path: &Path, region: &mut Region<'_>) -> Result<()> {
    let mut source =
        File::open(path).with_context(|| format!("opening the pool {}", path.display()))?;
    io::copy(&mut source, region)
        .with_context(|| format!("writing the pool {} into the disk", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn ext4(bytes: usize) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let mut image = vec![0u8; bytes];
        image[MAGIC.0 as usize..][..2].copy_from_slice(&MAGIC.1);
        file.write_all(&image).unwrap();
        file
    }

    #[test]
    fn a_pool_is_measured_whole() {
        let pool = ext4(4096);
        assert_eq!(size(pool.path(), "ext4").unwrap(), 4096);
    }

    #[test]
    fn anything_that_is_not_the_declared_filesystem_is_refused() {
        let pool = ext4(4096);
        let err = size(pool.path(), "btrfs").unwrap_err().to_string();
        assert!(err.contains("assembly places ext4"), "{err}");

        let mut store_path = tempfile::NamedTempFile::new().unwrap();
        store_path.write_all(&vec![0u8; 8192]).unwrap();
        let err = size(store_path.path(), "ext4").unwrap_err().to_string();
        assert!(err.contains("no ext4 filesystem"), "{err}");
    }
}
