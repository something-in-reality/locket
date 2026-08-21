//! The pool: the partition that holds everything a reboot keeps, and, for a
//! host that bootstraps before its cluster can serve it, the closure it
//! converges into. Preparation lays the closure's store paths, the
//! registration that makes them valid to nix and the pointer naming the
//! toplevel into an ext4 filesystem, under the directories the layout is
//! formatted with. It runs as the owner the store belongs to, so the
//! paths land root-owned on the builder host that realised them.
//!
//! With no closure to ship there is no partition at all, and first boot
//! instantiates one from the same layout.

use std::io;
use std::path::{Path, PathBuf};

use fs_err::File;
use fs_err::os::unix::fs::FileExt;
use protocol::{Format, Label, Partition, Pool};
use walkdir::WalkDir;

use crate::Artifact;
use crate::error::{Error, Result};
use crate::image::disk::Region;

/// The ext superblock's magic, at the offset every ext filesystem carries it.
const MAGIC: (u64, [u8; 2]) = (0x438, [0x53, 0xef]);

/// The room the filesystem takes beyond the bytes it carries.
///
/// Metadata, the journal, and the slack a first boot writes into before repart
/// grows the partition into the machine's disk.
const SLACK: u64 = 512 << 20;

/// Prepares a filesystem carrying `closure`, shaped by the layout's
/// `section`.
///
/// The file is temporary: assembly copies it into the disk and the disk is
/// the artifact.
pub(super) async fn prepare(
    closure: &Artifact,
    section: &Partition,
) -> Result<tempfile::NamedTempFile> {
    if section.format != Format::Ext4 {
        return Err(Error::declared(format!(
            "expected the pool formatted `ext4`, found `{}`",
            section.format
        )));
    }
    if section.make_directories.is_empty() {
        return Err(Error::declared(
            "the layout's `pool` partition declares no MakeDirectories",
        ));
    }

    let staged = tempfile::tempdir()?;
    let bytes = stage(closure, section, staged.path()).await?;

    let file = tempfile::NamedTempFile::new()?;
    file.as_file().set_len(bytes + SLACK)?;
    mkfs(section.label, staged.path(), file.path()).await?;
    Ok(file)
}

/// Lays the closure out under `root` and returns the bytes it takes.
///
/// The store paths under `nix/store`, the registration that makes them valid to
/// nix, the pointer naming the toplevel, and the layout's own directories.
async fn stage(closure: &Artifact, section: &Partition, root: &Path) -> Result<u64> {
    for dir in &section.make_directories {
        let dir = root.join(dir.trim_start_matches('/'));
        fs_err::create_dir_all(&dir)?;
    }

    let store = root.join("nix/store");
    fs_err::create_dir_all(&store)?;
    let mut bytes = 0;
    for path in requisites(closure).await? {
        let name = path
            .file_name()
            .ok_or_else(|| Error::realised(format!("{} names no store path", path.display())))?;
        bytes += copy(&path, &store.join(name))?;
    }

    let registration = registration(closure).await?;
    bytes += registration.len() as u64;
    fs_err::write(root.join(Pool::declared().registration), &registration)?;

    std::os::unix::fs::symlink(closure.path(), root.join(Pool::declared().toplevel))
        .map_err(Error::assembly("writing the pointer to the closure"))?;
    Ok(bytes)
}

/// Returns every store path the closure reaches, the toplevel included.
async fn requisites(closure: &Artifact) -> Result<Vec<PathBuf>> {
    let out = proc::Command::new("nix")
        .args(["path-info", "--recursive"])
        .arg(closure.path())
        .output()
        .await?;
    let printed = String::from_utf8(out).map_err(|_| {
        Error::realised("expected store paths from `nix path-info`, found no UTF-8")
    })?;
    Ok(printed.split_whitespace().map(PathBuf::from).collect())
}

/// Returns the `nix-store --load-db` material for the closure, which the
/// first switch reads to make the shipped store paths valid.
async fn registration(closure: &Artifact) -> Result<Vec<u8>> {
    let paths = requisites(closure).await?;
    Ok(proc::Command::new("nix-store")
        .arg("--dump-db")
        .args(&paths)
        .output()
        .await?)
}

/// Formats `file` as ext4 populated from `root`.
///
/// mke2fs writes the tree in without a loop device and without mounting
/// anything.
async fn mkfs(label: Label, root: &Path, file: &Path) -> Result<()> {
    proc::Command::new("mkfs.ext4")
        .args(["-F", "-L", label.as_str(), "-d"])
        .arg(root)
        .arg(file)
        .output()
        .await?;
    Ok(())
}

/// Copies `src` to `dst`, links kept as links and modes carried.
///
/// A store path is bytes, permissions and link structure, and the machine that
/// boots it hashes none of that back.
fn copy(src: &Path, dst: &Path) -> Result<u64> {
    let mut bytes = 0;
    for entry in WalkDir::new(src).sort_by_file_name() {
        let entry = entry.map_err(io::Error::from)?;
        let to = dst.join(entry.path().strip_prefix(src).expect("walked under src"));
        if entry.file_type().is_dir() {
            fs_err::create_dir_all(&to)?;
        } else if entry.file_type().is_symlink() {
            let target = fs_err::read_link(entry.path())?;
            std::os::unix::fs::symlink(&target, &to)
                .map_err(Error::assembly("linking a store path into the pool"))?;
        } else {
            bytes += fs_err::copy(entry.path(), &to)?;
        }
    }
    Ok(bytes)
}

/// Returns the size of the filesystem at `path`, refused unless it is the
/// filesystem the layout declares.
pub(super) fn size(path: &Path, format: Format) -> Result<u64> {
    if format != Format::Ext4 {
        return Err(Error::declared(format!(
            "expected the pool formatted `ext4`, found `{format}`"
        )));
    }
    let file = File::open(path)?;
    let mut magic = [0u8; 2];
    file.read_exact_at(&mut magic, MAGIC.0)?;
    if magic != MAGIC.1 {
        return Err(Error::realised(format!(
            "expected an ext4 superblock in {}, found none",
            path.display()
        )));
    }
    Ok(file.metadata()?.len())
}

/// Copies the filesystem into its partition, byte for byte.
pub(super) fn write(path: &Path, region: &mut Region<'_>) -> Result<()> {
    let mut source = File::open(path)?;
    io::copy(&mut source, region).map_err(Error::assembly("writing the pool into the disk"))?;
    Ok(())
}

/// Returns a filesystem of `bytes` carrying the superblock magic: the file
/// preparation hands assembly, made without mke2fs.
#[cfg(test)]
pub(super) fn ext4(bytes: usize) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut image = vec![0u8; bytes];
    let magic = usize::try_from(MAGIC.0).expect("the superblock offset fits a usize");
    image[magic..][..2].copy_from_slice(&MAGIC.1);
    fs_err::write(file.path(), &image).unwrap();
    file
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::os::unix::fs::FileExt as _;

    use super::*;

    #[test]
    fn pool_is_measured_whole() {
        let pool = ext4(4096);
        assert_eq!(size(pool.path(), Format::Ext4).unwrap(), 4096);
    }

    #[test]
    fn anything_that_is_not_the_declared_filesystem_is_refused() {
        let pool = ext4(4096);
        let err = size(pool.path(), Format::Vfat).unwrap_err().to_string();
        assert!(err.contains("found `vfat`"), "{err}");

        let mut store_path = tempfile::NamedTempFile::new().unwrap();
        store_path.write_all(&vec![0u8; 8192]).unwrap();
        let err = size(store_path.path(), Format::Ext4)
            .unwrap_err()
            .to_string();
        assert!(err.contains("ext4 superblock"), "{err}");
    }

    #[test]
    fn pool_is_written_byte_for_byte() {
        let pool = ext4(1 << 16);
        let disk = tempfile::NamedTempFile::new().unwrap();
        disk.as_file().set_len(1 << 20).unwrap();
        let mut region = Region::new(disk.as_file(), 1 << 12, 1 << 20);
        write(pool.path(), &mut region).unwrap();

        let mut read = vec![0u8; 1 << 16];
        disk.as_file().read_exact_at(&mut read, 1 << 12).unwrap();
        assert_eq!(read, fs_err::read(pool.path()).unwrap());
    }

    #[test]
    fn store_path_is_copied_with_its_links() {
        let src = tempfile::tempdir().unwrap();
        fs_err::create_dir_all(src.path().join("bin")).unwrap();
        fs_err::write(src.path().join("bin/belmont-nixos"), b"elf").unwrap();
        std::os::unix::fs::symlink("bin/belmont-nixos", src.path().join("init")).unwrap();

        let dst = tempfile::tempdir().unwrap();
        let dst = dst.path().join("copy");
        let bytes = copy(src.path(), &dst).unwrap();

        assert_eq!(bytes, 3);
        assert_eq!(fs_err::read(dst.join("bin/belmont-nixos")).unwrap(), b"elf");
        assert!(
            dst.join("init")
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}
