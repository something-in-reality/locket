//! The files of events, on the host's disk: each under its hash in the directory `files`, so that
//! events with the same file share it.
//!
//! A file is written to `staging` while it is hashed, and takes its name before the event that names
//! it is appended. One that no event names is deleted once a day has passed: an append may be about
//! to name it, and a copy of the directory being taken may hold an event that did.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use kernel::blocking;
use parking_lot::Mutex;
use schema::database::{File, Hash};

use crate::disk;
use crate::error::Error;

/// How long a file that no event names is kept: a day, in milliseconds.
const GRACE: u64 = 24 * 60 * 60 * 1000;

/// The most bytes read of a file at a time.
const CHUNK: usize = 256 << 10;

/// A file's bytes as a message carries them. They end with an error where the file is not whole.
pub(crate) type Contents = BoxStream<'static, schema::Result<Bytes>>;

/// The files in the database's directory.
#[derive(Debug)]
pub(crate) struct Files {
    kept: PathBuf,
    staging: PathBuf,
    /// The number of files staged, which names the next one.
    staged: AtomicU64,
    /// Each file that no event named at the last sweep, and when a sweep first found it so.
    /// Locked while a file takes its name and while files are deleted.
    unnamed: Mutex<BTreeMap<Hash, u64>>,
}

/// A file whose bytes are on the disk and which has no name yet. Dropped, it is deleted.
#[derive(Debug)]
pub(crate) struct Staged {
    file: File,
    path: PathBuf,
}

impl Drop for Staged {
    fn drop(&mut self) {
        // Absent once it is kept; and what remains in `staging` is deleted when it is opened.
        drop(fs::remove_file(&self.path));
    }
}

impl Files {
    /// Returns whether `directory` was opened before, which makes the directory of its files.
    pub(crate) fn exist(directory: &Path) -> bool {
        directory.join("files").exists()
    }

    /// Opens the files in `directory`, and deletes those staged and never kept.
    ///
    /// # Errors
    ///
    /// Returns the disk's error.
    pub(crate) fn open(directory: &Path) -> io::Result<Files> {
        let (kept, staging) = (directory.join("files"), directory.join("staging"));
        if staging.exists() {
            fs::remove_dir_all(&staging)?;
        }
        fs::create_dir_all(&staging)?;
        fs::create_dir_all(&kept)?;
        disk::list(directory)?;
        Ok(Files {
            kept,
            staging,
            staged: AtomicU64::new(0),
            unnamed: Mutex::default(),
        })
    }

    /// Returns the path of the file `hash`.
    fn path(&self, hash: &Hash) -> PathBuf {
        self.kept.join(hash.to_string())
    }

    /// Writes `contents` to the disk, and returns the file they are.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Incomplete`] if `contents` end with an error, and the disk's error.
    pub(crate) async fn stage(&self, mut contents: Contents) -> Result<Staged, Error> {
        let number = self.staged.fetch_add(1, Ordering::Relaxed);
        let mut staged = Staged {
            file: File {
                hash: Hash::of(b""),
                size: 0,
            },
            path: self.staging.join(number.to_string()),
        };
        let mut file = disk::create(&staged.path)?;
        let mut hasher = blake3::Hasher::new();
        while let Some(chunk) = contents.next().await {
            let chunk = chunk.map_err(Error::Incomplete)?;
            blocking(|| {
                hasher.update(&chunk);
                file.write_all(&chunk)
            })?;
        }
        blocking(|| disk::sync(&file))?;
        staged.file = File {
            hash: Hash(hasher.finalize().into()),
            size: hasher.count(),
        };
        Ok(staged)
    }

    /// Names `staged` by its hash, for an event about to be appended, and returns what the event
    /// says of it.
    ///
    /// # Errors
    ///
    /// Returns the disk's error.
    pub(crate) fn keep(&self, staged: &Staged) -> io::Result<File> {
        let mut unnamed = self.unnamed.lock();
        disk::rename(&staged.path, &self.path(&staged.file.hash))?;
        unnamed.remove(&staged.file.hash);
        Ok(staged.file)
    }

    /// Returns the bytes of the file `hash`, verified against it as they are read, or `None` if it
    /// is not on the disk.
    ///
    /// # Errors
    ///
    /// Returns the disk's error.
    pub(crate) fn read(&self, hash: Hash) -> io::Result<Option<Contents>> {
        let file = match fs::File::open(self.path(&hash)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let reading = (file, blake3::Hasher::new());
        let chunks =
            futures::stream::try_unfold(reading, move |(mut file, mut hasher)| async move {
                let mut chunk = vec![0; CHUNK];
                let read = blocking(|| {
                    let read = file.read(&mut chunk)?;
                    hasher.update(&chunk[..read]);
                    Ok(read)
                });
                chunk.truncate(read.map_err(Error::Io)?);
                if !chunk.is_empty() {
                    return Ok(Some((Bytes::from(chunk), (file, hasher))));
                }
                if Hash(hasher.finalize().into()) == hash {
                    return Ok(None);
                }
                Err(schema::Error::Reject(format!("the file {hash} is damaged")))
            });
        Ok(Some(chunks.boxed()))
    }

    /// Deletes each file that no event has named since a sweep a day before `time`, where `named`
    /// returns whether an event names one now.
    ///
    /// # Errors
    ///
    /// Returns the disk's error.
    pub(crate) fn sweep(&self, time: u64, named: impl Fn(&Hash) -> bool) -> io::Result<()> {
        let mut unnamed = self.unnamed.lock();
        let mut found = BTreeMap::new();
        for entry in fs::read_dir(&self.kept)? {
            let entry = entry?;
            let hash = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok());
            let Some(hash) = hash.filter(|hash| !named(hash)) else {
                continue;
            };
            let since = unnamed.get(&hash).copied().unwrap_or(time);
            if since.saturating_add(GRACE) < time {
                fs::remove_file(entry.path())?;
            } else {
                found.insert(hash, since);
            }
        }
        *unnamed = found;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use futures::executor::block_on;
    use futures::stream;

    use super::*;
    use crate::disk::cut;

    /// Returns `chunks` as the bytes of a put's file.
    fn contents(chunks: Vec<schema::Result<&'static [u8]>>) -> Contents {
        let chunks = chunks.into_iter();
        stream::iter(chunks.map(|chunk| chunk.map(Bytes::from_static))).boxed()
    }

    /// Stages `bytes` in `files` and names them.
    fn keep(files: &Files, bytes: &'static [u8]) -> File {
        let staged = block_on(files.stage(contents(vec![Ok(bytes)]))).expect("staged");
        files.keep(&staged).expect("kept")
    }

    /// Returns the file `hash` of `files` read to its end, or `None` if it is not kept.
    fn read(files: &Files, hash: Hash) -> Option<schema::Result<Vec<u8>>> {
        let contents = files.read(hash).expect("the disk is read")?;
        let chunks: Vec<_> = block_on(contents.collect());
        let chunks: schema::Result<Vec<Bytes>> = chunks.into_iter().collect();
        Some(chunks.map(|chunks| chunks.concat()))
    }

    /// Returns the number of files in `directory`.
    fn count(directory: &Path) -> usize {
        fs::read_dir(directory).expect("a directory").count()
    }

    #[test]
    fn a_file_is_kept_once_under_its_hash_and_read_whole() {
        let directory = tempfile::tempdir().expect("a directory");
        let files = Files::open(directory.path()).expect("opened");
        let chunks = contents(vec![Ok(b"con"), Ok(b"tent")]);
        let staged = block_on(files.stage(chunks)).expect("staged");
        let file = files.keep(&staged).expect("kept");
        drop(staged);
        let expected = File {
            hash: Hash::of(b"content"),
            size: 7,
        };
        assert_eq!(file, expected);
        assert_eq!(keep(&files, b"content"), expected);
        assert_eq!(count(&files.kept), 1);
        assert_eq!(count(&files.staging), 0);
        assert_eq!(read(&files, file.hash), Some(Ok(b"content".to_vec())));
        assert_eq!(read(&files, Hash::of(b"another")), None);
    }

    #[test]
    fn a_file_that_is_kept_is_whole_after_a_power_cut() {
        cut::record();
        let directory = tempfile::tempdir().expect("a directory");
        let files = Files::open(directory.path()).expect("opened");
        let file = keep(&files, b"content");
        let left = tempfile::tempdir().expect("a directory");
        cut::power(directory.path(), left.path());
        let files = Files::open(left.path()).expect("opened");
        assert_eq!(read(&files, file.hash), Some(Ok(b"content".to_vec())));
    }

    #[test]
    fn a_file_whose_bytes_end_with_an_error_is_not_kept() {
        let directory = tempfile::tempdir().expect("a directory");
        let files = Files::open(directory.path()).expect("opened");
        let cut = schema::Error::Retry("cut off".to_owned());
        let staged = block_on(files.stage(contents(vec![Ok(b"con"), Err(cut.clone())])));
        assert_matches!(staged, Err(Error::Incomplete(error)) if error == cut);
        assert_eq!((count(&files.kept), count(&files.staging)), (0, 0));
    }

    #[test]
    fn a_damaged_file_ends_with_an_error() {
        let directory = tempfile::tempdir().expect("a directory");
        let files = Files::open(directory.path()).expect("opened");
        let file = keep(&files, b"content");
        fs::write(files.path(&file.hash), b"changed").expect("written");
        let read = read(&files, file.hash);
        assert_matches!(read, Some(Err(schema::Error::Reject(_))));
    }

    #[test]
    fn a_file_is_deleted_a_day_after_the_last_event_that_names_it() {
        let directory = tempfile::tempdir().expect("a directory");
        let files = Files::open(directory.path()).expect("opened");
        let (named, unnamed) = (keep(&files, b"named"), keep(&files, b"unnamed"));
        let sweep = |time| {
            let swept = files.sweep(time, |hash| *hash == named.hash);
            swept.expect("swept");
            count(&files.kept)
        };
        assert_eq!([sweep(0), sweep(GRACE)], [2, 2]);
        assert_eq!(
            keep(&files, b"unnamed"),
            unnamed,
            "an append names it again"
        );
        assert_eq!([sweep(GRACE + 1), sweep(2 * GRACE + 1)], [2, 2]);
        assert_eq!(sweep(2 * GRACE + 2), 1);
        assert_eq!(read(&files, named.hash), Some(Ok(b"named".to_vec())));
    }
}
