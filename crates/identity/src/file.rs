//! A file written whole: created in a temporary file beside its path, empty or as a copy of
//! another file, filled, synced, renamed to the path, and the directory synced, so a reader, and
//! the filesystem after a crash, finds either the complete file or what the path held before.
//! And the directory of large temporary files ([`large_temporary_dir`]).

use std::ffi::OsString;
use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use tempfile::{NamedTempFile, PersistError};

/// The mode a temporary file is created with: its owner's alone, until it takes its own.
const TEMPORARY: u32 = 0o600;

/// Writes the file at `path` with `mode`, `fill` writing its contents, and replaces what `path`
/// held.
///
/// # Errors
///
/// What `fill` returns, and the temporary file, the rename or a sync failing.
pub fn write<E: From<io::Error>>(
    path: impl AsRef<Path>,
    mode: u32,
    fill: impl FnOnce(&mut File) -> Result<(), E>,
) -> Result<(), E> {
    written(path.as_ref(), mode, empty, fill, |file, path| {
        file.persist(path)
    })
}

/// Writes the file at `path` with `mode`, `fill` writing its contents, and refuses a file already
/// at `path`.
///
/// # Errors
///
/// What `fill` returns, a file at `path`, and the temporary file, the rename or a sync failing.
pub fn create_new<E: From<io::Error>>(
    path: impl AsRef<Path>,
    mode: u32,
    fill: impl FnOnce(&mut File) -> Result<(), E>,
) -> Result<(), E> {
    written(path.as_ref(), mode, empty, fill, |file, path| {
        file.persist_noclobber(path)
    })
}

/// Writes the file at `path` with `mode` as a copy of the file `from`, `fill` changing its
/// contents, and refuses a file already at `path`.
///
/// The copy is a clone where the filesystem clones files, APFS, btrfs and XFS among them: it
/// shares `from`'s blocks, so it takes neither the time nor the space of its size, and a write to
/// it lands in blocks of its own, leaving `from` as it was. Elsewhere, among them across two
/// filesystems, it is a copy of `from`'s bytes. `from` may be read-only.
///
/// # Errors
///
/// What `fill` returns, `from` failing to read, a file at `path`, and the copy, the rename or a
/// sync failing.
pub fn create_new_from<E: From<io::Error>>(
    from: impl AsRef<Path>,
    path: impl AsRef<Path>,
    mode: u32,
    fill: impl FnOnce(&mut File) -> Result<(), E>,
) -> Result<(), E> {
    let from = from.as_ref();
    written(
        path.as_ref(),
        mode,
        |temporary| copy(from, temporary),
        fill,
        |file, path| file.persist_noclobber(path),
    )
}

/// Creates the empty file `path`, opened to read and write.
fn empty(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(TEMPORARY)
        .open(path)
}

/// Creates the file `to` as a clone of `from`, or a copy where the filesystem clones no file,
/// opened to read and write, and removes what it created at `to` when a step fails.
fn copy(from: &Path, to: &Path) -> io::Result<File> {
    let copied = reflink_copy::reflink_or_copy(from, to).and_then(|_| {
        fs::set_permissions(to, Permissions::from_mode(TEMPORARY))?;
        File::options().read(true).write(true).open(to)
    });
    // A file already at `to` is another's, which stays.
    if let Err(error) = &copied
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        fs::remove_file(to).ok();
    }
    copied
}

/// Returns the directory of large temporary files, as systemd's file-hierarchy(7) places them:
/// `$TMPDIR` when set, and otherwise `/var/tmp`, which is on disk where `/tmp` is a tmpfs.
#[must_use]
pub fn large_temporary_dir() -> PathBuf {
    large_temporary_in(std::env::var_os("TMPDIR"))
}

/// Returns `tmpdir` when it names a directory, and otherwise `/var/tmp`.
fn large_temporary_in(tmpdir: Option<OsString>) -> PathBuf {
    tmpdir
        .filter(|tmpdir| !tmpdir.is_empty())
        .map_or_else(|| PathBuf::from("/var/tmp"), PathBuf::from)
}

/// Creates a temporary file beside `path` with `create`, gives it `mode`, fills it, syncs it,
/// `persist`s it at `path`, and syncs the directory.
fn written<E: From<io::Error>>(
    path: &Path,
    mode: u32,
    create: impl FnMut(&Path) -> io::Result<File>,
    fill: impl FnOnce(&mut File) -> Result<(), E>,
    persist: fn(NamedTempFile, &Path) -> Result<File, PersistError>,
) -> Result<(), E> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::Builder::new().make_in(directory, create)?;
    file.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    fill(file.as_file_mut())?;
    file.as_file().sync_all()?;
    persist(file, path).map_err(|error| error.error)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;

    use super::*;

    // A large temporary file goes to `$TMPDIR` when set, and otherwise to `/var/tmp`, never to
    // `/tmp`, which is often a tmpfs.
    #[test]
    fn large_temporary_files_go_to_tmpdir_or_var_tmp() {
        assert_eq!(large_temporary_in(None), Path::new("/var/tmp"));
        assert_eq!(
            large_temporary_in(Some(OsString::new())),
            Path::new("/var/tmp")
        );
        assert_eq!(
            large_temporary_in(Some(OsString::from("/scratch"))),
            Path::new("/scratch")
        );
    }

    // A write replaces the file whole with its mode; a create_new refuses a file already there
    // and leaves it as it was.
    #[test]
    fn write_replaces_and_create_new_refuses() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("file");
        write(&path, 0o640, |file| file.write_all(b"one")).expect("the write");
        write(&path, 0o600, |file| file.write_all(b"two")).expect("the write");
        assert_eq!(fs::read(&path).expect("the file"), b"two");
        let mode = fs::metadata(&path)
            .expect("its metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let refused = create_new(&path, 0o600, |file| file.write_all(b"three"));
        assert_eq!(
            refused.expect_err("a file is there").kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).expect("the file"), b"two");
        assert_eq!(fs::read_dir(dir.path()).expect("the directory").count(), 1);
    }

    /// A read-only file of 4 MiB in `dir`, each byte its offset modulo 251, and its bytes.
    fn source(dir: &Path) -> (PathBuf, Vec<u8>) {
        let path = dir.join("source");
        let bytes: Vec<u8> = (0..4 << 20)
            .map(|offset: u32| (offset % 251) as u8)
            .collect();
        fs::write(&path, &bytes).expect("the source");
        fs::set_permissions(&path, Permissions::from_mode(0o444)).expect("its mode");
        (path, bytes)
    }

    // A copy of a read-only file holds its bytes with its own mode; a write to the copy changes
    // the copy alone, and the source keeps its bytes and its mode.
    #[test]
    fn create_new_from_copies_and_leaves_the_source() {
        use std::io::{Seek as _, SeekFrom};

        let dir = tempfile::tempdir().expect("a directory");
        let (from, bytes) = source(dir.path());
        let path = dir.path().join("copy");
        create_new_from(&from, &path, 0o600, |file| {
            assert_eq!(
                file.metadata().expect("its metadata").len(),
                bytes.len() as u64
            );
            file.seek(SeekFrom::Start(1 << 20))?;
            file.write_all(b"credential")
        })
        .expect("the copy");

        let mut expected = bytes.clone();
        expected[1 << 20..(1 << 20) + 10].copy_from_slice(b"credential");
        assert!(fs::read(&path).expect("the copy") == expected);
        assert!(fs::read(&from).expect("the source") == bytes);
        let mode = |path: &Path| {
            fs::metadata(path)
                .expect("its metadata")
                .permissions()
                .mode()
        };
        assert_eq!(mode(&path) & 0o777, 0o600);
        assert_eq!(mode(&from) & 0o777, 0o444);
        assert_eq!(fs::read_dir(dir.path()).expect("the directory").count(), 2);
    }

    // A copy refuses a file already at its path and leaves it as it was, and a copy whose fill
    // fails, or whose source is missing, leaves nothing behind.
    #[test]
    fn create_new_from_refuses_and_cleans_up() {
        let dir = tempfile::tempdir().expect("a directory");
        let (from, _) = source(dir.path());
        let path = dir.path().join("copy");
        fs::write(&path, b"there").expect("a file");
        let refused = create_new_from(&from, &path, 0o600, |_| Ok::<_, io::Error>(()));
        assert_eq!(
            refused.expect_err("a file is there").kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).expect("the file"), b"there");
        fs::remove_file(&path).expect("the removal");

        let failed = create_new_from(&from, &path, 0o600, |_| {
            Err(io::Error::other("the fill failed"))
        });
        assert!(failed.is_err());
        let missing = create_new_from(dir.path().join("missing"), &path, 0o600, |_| {
            Ok::<_, io::Error>(())
        });
        assert_eq!(
            missing.expect_err("no source").kind(),
            io::ErrorKind::NotFound
        );
        let names: Vec<_> = fs::read_dir(dir.path())
            .expect("the directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(names, ["source"]);
    }
}
