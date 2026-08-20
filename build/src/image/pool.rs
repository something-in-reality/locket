//! The pool: the partition that holds everything a reboot keeps, and — for a
//! host that bootstraps before its cluster can serve it — the closure it
//! converges into. Preparation lays the closure's store paths, the
//! registration that makes them valid to nix and the pointer naming the
//! toplevel into an ext4 filesystem, under the directories the layout is
//! formatted with. It runs as the principal the store belongs to, so the
//! paths land root-owned on the builder host that realised them.
//!
//! With no closure to ship there is no partition at all, and first boot
//! instantiates one from the same layout.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use protocol::pool::{REGISTRATION, TOPLEVEL};
use protocol::{Format, Label, Partition};
use walkdir::WalkDir;

use crate::Artifact;
use crate::image::disk::Region;

/// The ext superblock's magic, at the offset every ext filesystem carries it.
const MAGIC: (u64, [u8; 2]) = (0x438, [0x53, 0xef]);

/// The room the filesystem takes beyond the bytes it carries: metadata, the
/// journal, and the slack a first boot writes into before repart grows the
/// partition into the machine's disk.
const SLACK: u64 = 512 << 20;

/// Prepare a filesystem carrying `closure`, shaped by the layout's `section`.
/// The file is temporary: assembly copies it into the disk and the disk is
/// the artifact.
pub async fn prepare(closure: &Artifact, section: &Partition) -> Result<tempfile::NamedTempFile> {
    if section.format != Format::Ext4 {
        bail!(
            "the layout formats the pool `{}`; preparation makes ext4 — declare `ext4`",
            section.format
        );
    }
    if section.make_directories.is_empty() {
        bail!(
            "the layout's `pool` partition declares no MakeDirectories; a pool with no \
             directories to make carries neither the store nor the persist root the system \
             binds — declare them on the pool partition"
        );
    }

    let staged = tempfile::tempdir().context("a directory to stage the pool in")?;
    let bytes = stage(closure, section, staged.path()).await?;

    let file = tempfile::NamedTempFile::new().context("a file for the pool")?;
    file.as_file()
        .set_len(bytes + SLACK)
        .context("sizing the pool")?;
    mkfs(section.label, staged.path(), file.path()).await?;
    Ok(file)
}

/// Lay the closure out under `root` and answer the bytes it takes: the store
/// paths under `nix/store`, the registration that makes them valid to nix,
/// the pointer naming the toplevel, and the layout's own directories.
async fn stage(closure: &Artifact, section: &Partition, root: &Path) -> Result<u64> {
    for dir in &section.make_directories {
        let dir = root.join(dir.trim_start_matches('/'));
        std::fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
    }

    let store = root.join("nix/store");
    std::fs::create_dir_all(&store).with_context(|| format!("making {}", store.display()))?;
    let mut bytes = 0;
    for path in requisites(closure).await? {
        let name = path
            .file_name()
            .with_context(|| format!("{} names no store path", path.display()))?;
        bytes += copy(&path, &store.join(name))?;
    }

    let registration = registration(closure).await?;
    bytes += registration.len() as u64;
    std::fs::write(root.join(REGISTRATION), &registration).context("writing the registration")?;

    std::os::unix::fs::symlink(closure.path(), root.join(TOPLEVEL))
        .context("writing the pointer to the closure")?;
    Ok(bytes)
}

/// Every store path the closure reaches, the toplevel included.
async fn requisites(closure: &Artifact) -> Result<Vec<PathBuf>> {
    let out = proc::Command::new("nix")
        .args(["path-info", "--recursive"])
        .arg(closure.path())
        .output()
        .await?;
    let printed = String::from_utf8(out).context("nix printed a path that is not UTF-8")?;
    Ok(printed.split_whitespace().map(PathBuf::from).collect())
}

/// `nix-store --load-db` material for the closure, which the first switch
/// reads to make the shipped store paths valid.
async fn registration(closure: &Artifact) -> Result<Vec<u8>> {
    let paths = requisites(closure).await?;
    Ok(proc::Command::new("nix-store")
        .arg("--dump-db")
        .args(&paths)
        .output()
        .await?)
}

/// Format `file` as ext4 populated from `root`. mke2fs writes the tree in
/// without a loop device and without mounting anything.
async fn mkfs(label: Label, root: &Path, file: &Path) -> Result<()> {
    proc::Command::new("mkfs.ext4")
        .args(["-F", "-L", label.as_str(), "-d"])
        .arg(root)
        .arg(file)
        .output()
        .await?;
    Ok(())
}

/// Copy `src` to `dst`, links kept as links and modes carried: a store path
/// is bytes, permissions and link structure, and the machine that boots it
/// hashes none of that back.
fn copy(src: &Path, dst: &Path) -> Result<u64> {
    let mut bytes = 0;
    for entry in WalkDir::new(src).sort_by_file_name() {
        let entry = entry.with_context(|| format!("walking {}", src.display()))?;
        let to = dst.join(entry.path().strip_prefix(src).expect("walked under src"));
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&to).with_context(|| format!("making {}", to.display()))?;
        } else if entry.file_type().is_symlink() {
            let target = std::fs::read_link(entry.path())
                .with_context(|| format!("reading the link {}", entry.path().display()))?;
            std::os::unix::fs::symlink(&target, &to)
                .with_context(|| format!("linking {}", to.display()))?;
        } else {
            bytes += std::fs::copy(entry.path(), &to)
                .with_context(|| format!("copying {}", entry.path().display()))?;
        }
    }
    Ok(bytes)
}

/// The size of the filesystem at `path`, refused unless it is the filesystem
/// the layout declares.
pub fn size(path: &Path, format: Format) -> Result<u64> {
    if format != Format::Ext4 {
        bail!("the layout formats the pool `{format}`; assembly places ext4 — declare `ext4`");
    }
    let file = File::open(path).with_context(|| format!("opening the pool {}", path.display()))?;
    let mut magic = [0u8; 2];
    file.read_exact_at(&mut magic, MAGIC.0)
        .with_context(|| format!("reading the pool {}", path.display()))?;
    if magic != MAGIC.1 {
        bail!(
            "{} is no ext4 filesystem; the pool is prepared from the closure that was realised \
             for this host — re-run the build",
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

/// A filesystem of `bytes` carrying the superblock magic: the file
/// preparation hands assembly, made without mke2fs.
#[cfg(test)]
pub(super) fn ext4(bytes: usize) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut image = vec![0u8; bytes];
    image[MAGIC.0 as usize..][..2].copy_from_slice(&MAGIC.1);
    std::fs::write(file.path(), &image).unwrap();
    file
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    #[test]
    fn a_pool_is_measured_whole() {
        let pool = ext4(4096);
        assert_eq!(size(pool.path(), Format::Ext4).unwrap(), 4096);
    }

    #[test]
    fn anything_that_is_not_the_declared_filesystem_is_refused() {
        let pool = ext4(4096);
        let err = size(pool.path(), Format::Vfat).unwrap_err().to_string();
        assert!(err.contains("assembly places ext4"), "{err}");

        let mut store_path = tempfile::NamedTempFile::new().unwrap();
        store_path.write_all(&vec![0u8; 8192]).unwrap();
        let err = size(store_path.path(), Format::Ext4)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no ext4 filesystem"), "{err}");
    }

    /// A pool is placed as it was prepared: the region takes the filesystem's
    /// bytes and rewrites none of them.
    #[test]
    fn a_pool_is_written_byte_for_byte() {
        let pool = ext4(1 << 16);
        let disk = tempfile::NamedTempFile::new().unwrap();
        disk.as_file().set_len(1 << 20).unwrap();
        let mut region = Region::new(disk.as_file(), 1 << 12, 1 << 20);
        write(pool.path(), &mut region).unwrap();

        let mut read = vec![0u8; 1 << 16];
        disk.as_file().read_exact_at(&mut read, 1 << 12).unwrap();
        assert_eq!(read, std::fs::read(pool.path()).unwrap());
    }

    /// A store path is copied whole: its links stay links, so what the
    /// machine mounts is what nix realised.
    #[test]
    fn a_store_path_is_copied_with_its_links() {
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("bin")).unwrap();
        std::fs::write(src.path().join("bin/belmont-nixos"), b"elf").unwrap();
        std::os::unix::fs::symlink("bin/belmont-nixos", src.path().join("init")).unwrap();

        let dst = tempfile::tempdir().unwrap();
        let dst = dst.path().join("copy");
        let bytes = copy(src.path(), &dst).unwrap();

        assert_eq!(bytes, 3);
        assert_eq!(
            std::fs::read(dst.join("bin/belmont-nixos")).unwrap(),
            b"elf"
        );
        assert!(
            dst.join("init")
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}
