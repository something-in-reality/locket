//! The store: content by hash, in files under one directory.
//!
//! | Path | Holds |
//! |---|---|
//! | `blobs/<hash>/` | A blob: its `data`, the post-order bao `outboard` of it, its `media-type`, and `since` |
//! | `uploads/<id>/` | An upload: its `owner`, its `data`, the `outboard` of the blocks of it hashed, `since`, and, once a commit begins, its `media-type` |
//! | `pins/<hash>` | A pin, as an empty file |
//! | `tmp/` | What is being written or removed |
//!
//! `<hash>` is 64 hexadecimal digits and `<id>` 16. `since` holds a time in nanoseconds since the
//! Unix epoch: when the upload began, or when the blob was last added or unpinned. `owner` holds
//! the principal that began the upload.
//!
//! # Invariants
//!
//! - An entry of `blobs/` or `uploads/` is complete. An upload is written under `tmp/` and renamed
//!   into `uploads/`. A commit syncs the upload's `data` and `outboard` and renames the upload to
//!   `blobs/<hash>`, where `<hash>` is the root of the outboard computed from that data. An entry
//!   leaves by being renamed into `tmp/` before it is removed. A file of an entry is replaced by
//!   renaming a synced file from `tmp/` over it.
//! - An upload's data only grows: bytes written over it must equal it. Each write extends the
//!   outboard, whose state is its own length, so a write that stopped part way is completed by
//!   the next. An upload whose commit began holds its `media-type` and takes no more writes, so a
//!   commit that stopped part way is completed by the next commit.
//! - Every byte returned has been verified against its blob's hash through the outboard, a chunk
//!   group at a time. Content that fails is [`Error::Retry`] naming the hash, never wrong bytes.
//! - One instance uses the directory, and each call runs to its end without yielding: between
//!   calls nothing under `tmp/` is in use, and a [sweep](Store::sweep) removes all of it.
//!
//! A crash between two steps therefore leaves an upload its next write or commit completes, or
//! entries under `tmp/`; a blob is held whole or not at all.
//!
//! Memory is bounded by [`CHUNK`] and a few blocks, whatever a blob's size. A call's work is one
//! chunk of content, or a few entries of a sweep.

use std::fs::{self, File, OpenOptions, ReadDir};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use bao_tree::io::EncodeError;
use bao_tree::io::outboard::PostOrderOutboard;
use bao_tree::io::sync::{ReadAt, encode_ranges_validated};
use bao_tree::{BaoTree, ChunkNum, ChunkRanges};
use locket::blob::{CHUNK, GRACE};
use locket::{Blob, Error, Hash, Principal, Result};

use crate::outboard::{self, BLOCK, BLOCK_BYTES, BLOCK_CHUNKS};

/// The directory of blobs, each named by its hash.
const BLOBS: &str = "blobs";
/// The directory of uploads, each named by its id.
const UPLOADS: &str = "uploads";
/// The directory of pins, each named by the hash it keeps.
const PINS: &str = "pins";
/// The directory of what is being written or removed.
const TMP: &str = "tmp";

/// An entry's content.
const DATA: &str = "data";
/// An entry's post-order bao outboard.
const OUTBOARD: &str = "outboard";
/// A blob's media type.
const MEDIA_TYPE: &str = "media-type";
/// The time an entry's grace runs from.
const SINCE: &str = "since";
/// The principal that began an upload.
const OWNER: &str = "owner";

/// The directories a sweep passes over, in order.
const SWEPT: [&str; 3] = [TMP, UPLOADS, BLOBS];
/// The entries a sweep judges in one call.
const STEP: usize = 64;
/// The least time between the starts of two passes of a sweep.
const PASS: Duration = Duration::from_hours(1);

/// A store of blobs in a directory.
#[derive(Debug, Clone)]
pub(crate) struct Store {
    root: PathBuf,
}

/// A sweep's progress through the store's entries, which removes those whose grace has passed.
#[derive(Debug)]
pub(crate) struct Sweep {
    /// The directory being passed over, by its index in [`SWEPT`], and its entries left.
    pass: Option<(usize, ReadDir)>,
    /// When the next pass may start, in nanoseconds since the Unix epoch.
    next: u64,
}

impl Sweep {
    /// Returns a sweep whose first pass starts at its first call.
    pub(crate) const fn new() -> Sweep {
        Sweep { pass: None, next: 0 }
    }
}

impl Store {
    /// Opens the store in `root`, and makes its directories where they are missing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where a directory cannot be made.
    pub(crate) fn open(root: impl Into<PathBuf>) -> Result<Store> {
        let root = root.into();
        for directory in [BLOBS, UPLOADS, PINS, TMP] {
            fs::create_dir_all(root.join(directory))
                .map_err(|error| Error::Retry(format!("failed to open the store: {error}")))?;
        }
        Ok(Store { root })
    }

    /// Begins an upload owned by `owner` at `now`, and returns its id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the upload cannot be written.
    pub(crate) fn begin(&self, owner: &Principal, now: u64) -> Result<u64> {
        let io = |error: io::Error| Error::Retry(format!("failed to begin an upload: {error}"));
        let upload = getrandom::u64().map_err(|error| io(io::Error::other(error)))?;
        let tmp = self.tmp().map_err(io)?;
        fs::create_dir(&tmp).map_err(io)?;
        write_synced(&tmp.join(OWNER), &owner.to_string()).map_err(io)?;
        write_synced(&tmp.join(SINCE), &now.to_string()).map_err(io)?;
        File::create(tmp.join(DATA)).map_err(io)?;
        File::create(tmp.join(OUTBOARD)).map_err(io)?;
        fs::rename(&tmp, self.upload_path(upload)).map_err(io)?;
        Ok(upload)
    }

    /// Writes `bytes` at `offset` of the upload `upload` that `owner` began, and returns the
    /// upload's size after.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where `owner` began no upload `upload`, its commit began,
    /// `bytes` are more than [`CHUNK`], `offset` is past its end, or `bytes` differ from those it
    /// holds; [`Error::Retry`] where the upload cannot be read or written.
    pub(crate) fn append(
        &self,
        owner: &Principal,
        upload: u64,
        offset: u64,
        bytes: &[u8],
    ) -> Result<u64> {
        let io = |error: io::Error| Error::Retry(format!("failed to write upload {upload}: {error}"));
        if bytes.len() > CHUNK as usize {
            return Err(Error::Reject(format!("more than {CHUNK} bytes written")));
        }
        let path = self.upload(owner, upload)?;
        if fs::exists(path.join(MEDIA_TYPE)).map_err(io)? {
            return Err(Error::Reject(format!("upload {upload} is being committed")));
        }
        let mut data =
            OpenOptions::new().read(true).write(true).open(path.join(DATA)).map_err(io)?;
        let size = data.metadata().map_err(io)?.len();
        if offset > size {
            return Err(Error::Reject(format!("offset {offset} is past the upload's end {size}")));
        }
        let held = usize::try_from(size - offset).map_or(bytes.len(), |held| held.min(bytes.len()));
        let (over, after) = bytes.split_at(held);
        if !over.is_empty() {
            let mut held = vec![0; over.len()];
            data.seek(SeekFrom::Start(offset)).map_err(io)?;
            data.read_exact(&mut held).map_err(io)?;
            if held != over {
                return Err(Error::Reject(format!(
                    "bytes at offset {offset} differ from those upload {upload} holds"
                )));
            }
        }
        data.seek(SeekFrom::Start(size)).map_err(io)?;
        data.write_all(after).map_err(io)?;
        let size = size + after.len() as u64;
        let outboard =
            OpenOptions::new().read(true).write(true).open(path.join(OUTBOARD)).map_err(io)?;
        outboard::extend(&data, &outboard, size).map_err(io)?;
        Ok(size)
    }

    /// Commits the upload `upload` that `owner` began as a blob of `media_type` at `now`, and
    /// returns the blob.
    ///
    /// Where the store holds the content already, returns the blob held, whose grace runs from
    /// `now`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where `owner` began no upload `upload`; [`Error::Retry`] where
    /// the upload cannot be read or moved.
    pub(crate) fn commit(
        &self,
        owner: &Principal,
        upload: u64,
        media_type: &str,
        now: u64,
    ) -> Result<Blob> {
        let io =
            |error: io::Error| Error::Retry(format!("failed to commit upload {upload}: {error}"));
        let path = self.upload(owner, upload)?;
        self.replace(&path.join(MEDIA_TYPE), media_type).map_err(io)?;
        let open = |name: &str| OpenOptions::new().read(true).write(true).open(path.join(name));
        let data = open(DATA).map_err(io)?;
        let outboard = open(OUTBOARD).map_err(io)?;
        let size = data.metadata().map_err(io)?.len();
        let hash = Hash(*outboard::finish(&data, &outboard, size).map_err(io)?.as_bytes());
        data.sync_all().map_err(io)?;
        outboard.sync_all().map_err(io)?;
        let blob = self.blob_path(hash);
        if fs::exists(&blob).map_err(io)? {
            self.replace(&blob.join(SINCE), &now.to_string()).map_err(io)?;
            self.remove(&path).map_err(io)?;
            let media_type = fs::read_to_string(blob.join(MEDIA_TYPE)).map_err(io)?;
            return Ok(Blob { hash, size, media_type });
        }
        self.replace(&path.join(SINCE), &now.to_string()).map_err(io)?;
        fs::rename(&path, &blob).map_err(io)?;
        Ok(Blob { hash, size, media_type: media_type.to_owned() })
    }

    /// Returns the blob of `hash`, or `None` where the store holds none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the blob cannot be read.
    pub(crate) fn stat(&self, hash: Hash) -> Result<Option<Blob>> {
        let io = |error: io::Error| Error::Retry(format!("failed to read blob {hash}: {error}"));
        let path = self.blob_path(hash);
        let size = match fs::metadata(path.join(DATA)) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io(error)),
        };
        let media_type = fs::read_to_string(path.join(MEDIA_TYPE)).map_err(io)?;
        Ok(Some(Blob { hash, size, media_type }))
    }

    /// Returns at most `len` bytes of the blob of `hash` from `offset`, each chunk group of them
    /// verified against `hash`: fewer where the blob ends first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the store holds no blob of `hash` or `len` is more than
    /// [`CHUNK`]; [`Error::Retry`] where the range fails verification or cannot be read.
    pub(crate) fn read(&self, hash: Hash, offset: u64, len: u32) -> Result<Vec<u8>> {
        let io = |error: io::Error| Error::Retry(format!("failed to read blob {hash}: {error}"));
        if len > CHUNK {
            return Err(Error::Reject(format!("more than {CHUNK} bytes asked for")));
        }
        let path = self.blob_path(hash);
        let mut data = match File::open(path.join(DATA)) {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(Error::Reject(format!("no blob {hash}")));
            }
            Err(error) => return Err(io(error)),
        };
        let size = data.metadata().map_err(io)?.len();
        let end = offset.saturating_add(u64::from(len)).min(size);
        if offset >= end {
            return Ok(Vec::new());
        }
        // The range widened to whole blocks, each of which is verified.
        let (first, last) = (offset / BLOCK_BYTES, end.div_ceil(BLOCK_BYTES));
        let start = first * BLOCK_BYTES;
        let mut window = vec![
            0;
            usize::try_from((last * BLOCK_BYTES).min(size) - start)
                .expect("a range of at most a chunk and two blocks fits in memory")
        ];
        data.seek(SeekFrom::Start(start)).map_err(io)?;
        data.read_exact(&mut window).map_err(io)?;
        let outboard = File::open(path.join(OUTBOARD)).map_err(io)?;
        let outboard = PostOrderOutboard {
            root: blake3::Hash::from_bytes(hash.0),
            tree: BaoTree::new(size, BLOCK),
            data: At(&outboard),
        };
        let ranges =
            ChunkRanges::from(ChunkNum(first * BLOCK_CHUNKS)..ChunkNum(last * BLOCK_CHUNKS));
        let content = Window { start, bytes: &window };
        match encode_ranges_validated(content, outboard, &ranges, io::sink()) {
            Ok(()) => {}
            Err(EncodeError::Io(error)) if error.kind() != io::ErrorKind::UnexpectedEof => {
                return Err(io(error));
            }
            Err(_) => return Err(Error::Retry(format!("blob {hash} fails verification"))),
        }
        window.truncate(usize::try_from(end - start).expect("the range is in the window"));
        window.drain(..usize::try_from(offset - start).expect("the range is in the window"));
        Ok(window)
    }

    /// Pins the blob of each of `hashes`, held or not.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where a pin cannot be written.
    pub(crate) fn pin(&self, hashes: &[Hash]) -> Result<()> {
        for hash in hashes {
            File::create(self.pin_path(*hash))
                .map_err(|error| Error::Retry(format!("failed to pin blob {hash}: {error}")))?;
        }
        Ok(())
    }

    /// Unpins the blob of each of `hashes` at `now`: the grace of each that was pinned and is
    /// held runs from `now`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where a pin cannot be removed.
    pub(crate) fn unpin(&self, hashes: &[Hash], now: u64) -> Result<()> {
        for hash in hashes {
            let io =
                |error: io::Error| Error::Retry(format!("failed to unpin blob {hash}: {error}"));
            let pin = self.pin_path(*hash);
            if !fs::exists(&pin).map_err(io)? {
                continue;
            }
            let blob = self.blob_path(*hash);
            if fs::exists(&blob).map_err(io)? {
                self.replace(&blob.join(SINCE), &now.to_string()).map_err(io)?;
            }
            fs::remove_file(&pin).map_err(io)?;
        }
        Ok(())
    }

    /// Judges at most a few entries of `sweep`'s pass at `now`, and removes those whose grace
    /// has passed: everything under `tmp/`, an upload [`GRACE`] after it began, and a blob not
    /// pinned [`GRACE`] after it was last added or unpinned.
    ///
    /// A pass starts at most once an hour. An entry that cannot be judged or removed is kept
    /// until a later pass.
    pub(crate) fn sweep(&self, sweep: &mut Sweep, now: u64) {
        for _ in 0..STEP {
            if sweep.pass.is_none() {
                if now < sweep.next {
                    return;
                }
                sweep.next = now.saturating_add(nanos(PASS));
                sweep.pass = self.entries(0);
            }
            let Some((index, entries)) = &mut sweep.pass else {
                return;
            };
            match entries.next() {
                Some(Ok(entry)) => {
                    let _kept = self.judge(SWEPT[*index], &entry.path(), now);
                }
                Some(Err(_)) => {}
                None => {
                    let next = *index + 1;
                    sweep.pass = self.entries(next);
                }
            }
        }
    }

    /// Returns the entries of the directory a pass sweeps at `index` in [`SWEPT`].
    fn entries(&self, index: usize) -> Option<(usize, ReadDir)> {
        let entries = fs::read_dir(self.root.join(SWEPT.get(index)?)).ok()?;
        Some((index, entries))
    }

    /// Removes the entry at `path` of `directory` where its grace has passed at `now`.
    fn judge(&self, directory: &str, path: &Path, now: u64) -> io::Result<()> {
        if directory == TMP {
            return remove_entry(path);
        }
        if directory == BLOBS {
            let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
            if fs::exists(self.root.join(PINS).join(name))? {
                return Ok(());
            }
        }
        let since = fs::read_to_string(path.join(SINCE))?
            .trim()
            .parse::<u64>()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if now.saturating_sub(since) >= nanos(GRACE) {
            self.remove(path)?;
        }
        Ok(())
    }

    /// Returns the path of the upload `upload` that `owner` began.
    fn upload(&self, owner: &Principal, upload: u64) -> Result<PathBuf> {
        let path = self.upload_path(upload);
        match fs::read_to_string(path.join(OWNER)) {
            Ok(held) if held == owner.to_string() => Ok(path),
            Ok(_) => Err(Error::Reject(format!("no upload {upload}"))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Err(Error::Reject(format!("no upload {upload}")))
            }
            Err(error) => Err(Error::Retry(format!("failed to read upload {upload}: {error}"))),
        }
    }

    fn upload_path(&self, upload: u64) -> PathBuf {
        self.root.join(UPLOADS).join(format!("{upload:016x}"))
    }

    fn blob_path(&self, hash: Hash) -> PathBuf {
        self.root.join(BLOBS).join(hash.to_string())
    }

    fn pin_path(&self, hash: Hash) -> PathBuf {
        self.root.join(PINS).join(hash.to_string())
    }

    /// Returns a new path under `tmp/`.
    fn tmp(&self) -> io::Result<PathBuf> {
        let name = getrandom::u64().map_err(io::Error::other)?;
        Ok(self.root.join(TMP).join(format!("{name:016x}")))
    }

    /// Replaces the file at `path` with one holding `contents`, synced.
    fn replace(&self, path: &Path, contents: &str) -> io::Result<()> {
        let tmp = self.tmp()?;
        write_synced(&tmp, contents)?;
        fs::rename(&tmp, path)
    }

    /// Removes the entry at `path`: renames it under `tmp/`, then removes it.
    fn remove(&self, path: &Path) -> io::Result<()> {
        let tmp = self.tmp()?;
        fs::rename(path, &tmp)?;
        remove_entry(&tmp)
    }
}

/// Writes `contents` to a new file at `path`, and syncs it.
fn write_synced(path: &Path, contents: &str) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

/// Removes the file or directory at `path`.
fn remove_entry(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Returns `duration` in nanoseconds.
fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// A file read at offsets.
struct At<'a>(&'a File);

impl ReadAt for At<'_> {
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let mut file = self.0;
        file.seek(SeekFrom::Start(position))?;
        file.read(buffer)
    }
}

/// The bytes of a blob from `start`, read at offsets.
struct Window<'a> {
    start: u64,
    bytes: &'a [u8],
}

impl ReadAt for Window<'_> {
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let from = position
            .checked_sub(self.start)
            .and_then(|from| usize::try_from(from).ok())
            .ok_or(io::ErrorKind::InvalidInput)?;
        let rest = self.bytes.get(from..).unwrap_or_default();
        let len = rest.len().min(buffer.len());
        buffer[..len].copy_from_slice(&rest[..len]);
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outboard::tests::content;

    /// A time, in nanoseconds since the Unix epoch.
    const T0: u64 = 1_800_000_000_000_000_000;

    fn store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        (directory, store)
    }

    fn operator() -> Principal {
        Principal::Operator
    }

    /// Adds `content` in writes of `piece` bytes, and commits it at `now`.
    fn add(store: &Store, content: &[u8], piece: usize, now: u64) -> Blob {
        let upload = store.begin(&operator(), now).unwrap();
        let mut offset = 0;
        for bytes in content.chunks(piece) {
            offset = store.append(&operator(), upload, offset, bytes).unwrap();
        }
        assert_eq!(offset, content.len() as u64);
        store.commit(&operator(), upload, "application/octet-stream", now).unwrap()
    }

    /// Runs a pass of a sweep at `now`.
    fn sweep(store: &Store, now: u64) {
        store.sweep(&mut Sweep::new(), now);
    }

    fn entries(store: &Store, directory: &str) -> usize {
        fs::read_dir(store.root.join(directory)).unwrap().count()
    }

    #[test]
    fn adds_and_reads_a_blob() {
        let (_directory, store) = store();
        let content = content(3 * CHUNK as usize + 5);
        let blob = add(&store, &content, CHUNK as usize, T0);
        assert_eq!(blob.hash, Hash::of(&content));
        assert_eq!(blob.size, content.len() as u64);
        assert_eq!(blob.media_type, "application/octet-stream");
        assert_eq!(store.stat(blob.hash).unwrap(), Some(blob.clone()));
        assert_eq!(entries(&store, UPLOADS), 0);

        let mut read = Vec::new();
        while (read.len() as u64) < blob.size {
            read.extend(store.read(blob.hash, read.len() as u64, CHUNK).unwrap());
        }
        assert_eq!(read, content);
        for (offset, len) in [(12_345, 70_000), (0, 1), (16_383, 2), (blob.size - 3, 100)] {
            let start = offset as usize;
            let end = (start + len as usize).min(content.len());
            assert_eq!(store.read(blob.hash, offset, len).unwrap(), content[start..end]);
        }
        assert_eq!(store.read(blob.hash, blob.size, 10).unwrap(), Vec::<u8>::new());
        assert!(matches!(store.read(blob.hash, 0, CHUNK + 1), Err(Error::Reject(_))));

        let other = Hash::of(b"absent");
        assert_eq!(store.stat(other).unwrap(), None);
        assert!(matches!(store.read(other, 0, 1), Err(Error::Reject(_))));
    }

    #[test]
    fn adds_small_and_empty_blobs() {
        let (_directory, store) = store();
        for size in [0, 1, 16_384, 16_385] {
            let content = content(size);
            let blob = add(&store, &content, 1000, T0);
            assert_eq!(blob.hash, Hash::of(&content));
            assert_eq!(store.read(blob.hash, 0, CHUNK).unwrap(), content);
        }
    }

    #[test]
    fn resumes_an_upload() {
        let (_directory, store) = store();
        let content = content(300_000);
        let upload = store.begin(&operator(), T0).unwrap();
        assert_eq!(store.append(&operator(), upload, 0, &content[..100_000]), Ok(100_000));
        // Written again over what is held, and past it.
        assert_eq!(
            store.append(&operator(), upload, 50_000, &content[50_000..150_000]),
            Ok(150_000)
        );
        assert_eq!(store.append(&operator(), upload, 0, &content[..10]), Ok(150_000));

        let mut differing = content[140_000..160_000].to_vec();
        differing[0] ^= 1;
        assert!(matches!(
            store.append(&operator(), upload, 140_000, &differing),
            Err(Error::Reject(_))
        ));
        assert!(matches!(
            store.append(&operator(), upload, 150_001, &content[150_001..150_002]),
            Err(Error::Reject(_))
        ));
        let host = Principal::Host("exeter".into());
        assert!(matches!(
            store.append(&host, upload, 150_000, &content[150_000..]),
            Err(Error::Reject(_))
        ));
        assert!(matches!(store.commit(&host, upload, "text/plain", T0), Err(Error::Reject(_))));
        assert!(matches!(
            store.append(&operator(), upload, 0, &vec![0; CHUNK as usize + 1]),
            Err(Error::Reject(_))
        ));

        assert_eq!(store.append(&operator(), upload, 150_000, &content[150_000..]), Ok(300_000));
        let blob = store.commit(&operator(), upload, "text/plain", T0).unwrap();
        assert_eq!(blob.hash, Hash::of(&content));
        assert!(matches!(
            store.append(&operator(), upload, 0, &content[..1]),
            Err(Error::Reject(_))
        ));
    }

    #[test]
    fn refuses_a_corrupted_chunk() {
        let (_directory, store) = store();
        let content = content(200_000);
        let blob = add(&store, &content, CHUNK as usize, T0);
        let path = store.blob_path(blob.hash);

        let mut data = OpenOptions::new().write(true).open(path.join(DATA)).unwrap();
        data.seek(SeekFrom::Start(100_000)).unwrap();
        data.write_all(&[content[100_000] ^ 0xff]).unwrap();
        match store.read(blob.hash, 90_000, 20_000) {
            Err(Error::Retry(message)) => assert!(message.contains(&blob.hash.to_string())),
            other => panic!("read {other:?}"),
        }
        // A range of other blocks is verified alone, and returned.
        assert_eq!(store.read(blob.hash, 0, 16_384).unwrap(), content[..16_384]);
        assert_eq!(store.read(blob.hash, 120_000, 1000).unwrap(), content[120_000..121_000]);

        let mut outboard = OpenOptions::new().write(true).open(path.join(OUTBOARD)).unwrap();
        outboard.write_all(&[0; 64]).unwrap();
        assert!(matches!(store.read(blob.hash, 0, 16_384), Err(Error::Retry(_))));
        outboard.set_len(10).unwrap();
        assert!(matches!(store.read(blob.hash, 0, 16_384), Err(Error::Retry(_))));
    }

    #[test]
    fn commits_content_held() {
        let (_directory, store) = store();
        let content = content(50_000);
        let first = add(&store, &content, 7000, T0);
        let upload = store.begin(&operator(), T0).unwrap();
        store.append(&operator(), upload, 0, &content).unwrap();
        let second = store.commit(&operator(), upload, "text/plain", T0 + 1).unwrap();
        assert_eq!(second, first);
        assert_eq!(entries(&store, UPLOADS), 0);
        assert_eq!(entries(&store, BLOBS), 1);
    }

    #[test]
    fn completes_a_commit_that_stopped() {
        let (_directory, store) = store();
        let content = content(5 * 16_384 + 77);
        let upload = store.begin(&operator(), T0).unwrap();
        store.append(&operator(), upload, 0, &content).unwrap();
        // A commit that stopped once its outboard was finished, before the rename.
        let path = store.upload_path(upload);
        store.replace(&path.join(MEDIA_TYPE), "text/plain").unwrap();
        let open =
            |name: &str| OpenOptions::new().read(true).write(true).open(path.join(name)).unwrap();
        outboard::finish(&open(DATA), &open(OUTBOARD), content.len() as u64).unwrap();
        assert_eq!(store.stat(Hash::of(&content)).unwrap(), None);
        assert!(matches!(
            store.append(&operator(), upload, content.len() as u64, b"more"),
            Err(Error::Reject(_))
        ));

        let blob = store.commit(&operator(), upload, "text/plain", T0).unwrap();
        assert_eq!(blob.hash, Hash::of(&content));
        assert_eq!(store.read(blob.hash, 0, CHUNK).unwrap(), content);
    }

    #[test]
    fn removes_what_the_grace_has_passed() {
        let (_directory, store) = store();
        let grace = nanos(GRACE);
        let kept = add(&store, &content(1000), 1000, T0);
        let pinned = add(&store, &content(2000), 1000, T0);
        let upload = store.begin(&operator(), T0).unwrap();
        store.pin(&[pinned.hash, Hash::of(b"not held")]).unwrap();
        fs::create_dir(store.root.join(TMP).join("left")).unwrap();
        File::create(store.root.join(TMP).join("left").join(DATA)).unwrap();
        File::create(store.root.join(TMP).join("over")).unwrap();

        sweep(&store, T0 + grace - 1);
        assert_eq!(entries(&store, TMP), 0);
        assert!(store.stat(kept.hash).unwrap().is_some());
        assert_eq!(store.append(&operator(), upload, 0, b"bytes"), Ok(5));

        sweep(&store, T0 + grace);
        assert_eq!(store.stat(kept.hash).unwrap(), None);
        assert!(store.stat(pinned.hash).unwrap().is_some());
        assert!(matches!(store.append(&operator(), upload, 5, b"more"), Err(Error::Reject(_))));

        // Kept while pinned, then for the grace after it is unpinned.
        let unpinned = T0 + 10 * grace;
        sweep(&store, unpinned);
        assert!(store.stat(pinned.hash).unwrap().is_some());
        store.unpin(&[pinned.hash, Hash::of(b"never pinned")], unpinned).unwrap();
        sweep(&store, unpinned + grace - 1);
        assert!(store.stat(pinned.hash).unwrap().is_some());
        sweep(&store, unpinned + grace);
        assert_eq!(store.stat(pinned.hash).unwrap(), None);
        assert_eq!(entries(&store, BLOBS), 0);
        assert_eq!(entries(&store, UPLOADS), 0);
        assert_eq!(entries(&store, TMP), 0);

        // Adding content held makes its grace run from then.
        let again = add(&store, &content(3000), 1000, T0);
        add(&store, &content(3000), 1000, T0 + grace);
        sweep(&store, T0 + 2 * grace - 1);
        assert!(store.stat(again.hash).unwrap().is_some());
    }

    #[test]
    fn sweeps_a_few_entries_a_call() {
        let (_directory, store) = store();
        for index in 0..2 * STEP {
            File::create(store.root.join(TMP).join(index.to_string())).unwrap();
        }
        let mut progress = Sweep::new();
        store.sweep(&mut progress, T0);
        assert!(entries(&store, TMP) > 0);
        store.sweep(&mut progress, T0);
        store.sweep(&mut progress, T0);
        assert_eq!(entries(&store, TMP), 0);
        // The next pass starts an hour after this one.
        File::create(store.root.join(TMP).join("late")).unwrap();
        store.sweep(&mut progress, T0 + 1);
        assert_eq!(entries(&store, TMP), 1);
        store.sweep(&mut progress, T0 + nanos(PASS));
        assert_eq!(entries(&store, TMP), 0);
    }
}
