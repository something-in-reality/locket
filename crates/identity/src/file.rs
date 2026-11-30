//! A file written whole: filled in a temporary file beside its path, synced, renamed to the path,
//! and the directory synced, so a reader, and the filesystem after a crash, finds either the
//! complete file or what the path held before.

use std::fs::{File, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use tempfile::{NamedTempFile, PersistError};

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
    written(path.as_ref(), mode, fill, |file, path| file.persist(path))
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
    written(path.as_ref(), mode, fill, |file, path| {
        file.persist_noclobber(path)
    })
}

/// Fills a temporary file beside `path` with `mode`, syncs it, `persist`s it at `path`, and syncs
/// the directory.
fn written<E: From<io::Error>>(
    path: &Path,
    mode: u32,
    fill: impl FnOnce(&mut File) -> Result<(), E>,
    persist: fn(NamedTempFile, &Path) -> Result<File, PersistError>,
) -> Result<(), E> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = NamedTempFile::new_in(directory)?;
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
}
