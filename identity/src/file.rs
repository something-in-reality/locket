//! Atomic file writes, and an operation on a path that may be absent ([`optional`]).
//!
//! Each write creates the path's missing directories, fills a temporary file beside the path,
//! syncs it, renames it over the path and syncs the directory. A reader, or the filesystem after a
//! crash, sees the whole new file or the old one.

use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;

use tempfile::{NamedTempFile, PersistError};

/// The mode of a temporary file until it takes its own.
const TEMPORARY: u32 = 0o600;

/// Writes the file at `path` with `mode` and the contents `fill` writes, replacing what `path`
/// held.
///
/// # Errors
///
/// The error of `fill`, and any I/O error.
pub fn write<E: From<io::Error>>(
    path: impl AsRef<Path>,
    mode: u32,
    fill: impl FnOnce(&mut File) -> Result<(), E>,
) -> Result<(), E> {
    written(path.as_ref(), mode, fill, |file, path| file.persist(path))
}

/// Writes a new file at `path` with `mode` and the contents `fill` writes.
///
/// # Errors
///
/// The error of `fill`, and any I/O error, of kind
/// [`AlreadyExists`](io::ErrorKind::AlreadyExists) if a file exists at `path`.
pub fn create_new<E: From<io::Error>>(
    path: impl AsRef<Path>,
    mode: u32,
    fill: impl FnOnce(&mut File) -> Result<(), E>,
) -> Result<(), E> {
    written(path.as_ref(), mode, fill, |file, path| {
        file.persist_noclobber(path)
    })
}

/// Returns the result of an operation on a path, `None` where the path does not exist.
///
/// # Errors
///
/// The operation's error, unless of kind [`NotFound`](io::ErrorKind::NotFound).
///
/// # Examples
///
/// ```
/// use identity::file;
///
/// assert_eq!(file::optional(fs_err::read("/nonexistent"))?, None);
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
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

/// Writes `path` atomically: creates its directory and an empty temporary file beside it, sets
/// `mode`, fills and syncs it, `persist`s it at `path` and syncs the directory.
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
    fs::create_dir_all(directory)?;
    let mut file = tempfile::Builder::new().make_in(directory, empty)?;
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
    use std::io::Write as _;

    use super::*;

    #[test]
    fn a_failed_write_leaves_the_old_file() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("file");
        write(&path, 0o600, |file| file.write_all(b"old")).expect("the first write");
        let failed = write(&path, 0o600, |file| {
            file.write_all(b"new")?;
            Err(io::Error::other("the fill failed"))
        });
        assert_eq!(
            failed.map_err(|error| error.kind()),
            Err(io::ErrorKind::Other)
        );
        assert_eq!(fs::read(&path).expect("the file"), b"old");
    }
}
