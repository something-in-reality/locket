//! What makes bytes on the host's disk survive a power cut: a file's bytes once it is
//! [synced](sync), and its name once its directory is. A test records both, reconstructs the
//! directory as a power cut leaves it, and makes a step fail.
//!
//! Bytes whose sync fails may stay in the system's cache alone: they are read as if the disk held
//! them, and a later sync that succeeds says nothing of them. [Written](write) again, they are part
//! of the next sync.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;

/// Returns the file `path`, empty, to read and write.
///
/// # Errors
///
/// Returns the disk's error.
pub(crate) fn create(path: &Path) -> io::Result<File> {
    #[cfg(any(test, feature = "test-utils"))]
    cut::room()?;
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(true);
    let file = options.open(path)?;
    #[cfg(any(test, feature = "test-utils"))]
    cut::created(&file)?;
    Ok(file)
}

/// Reserves room on the disk for the `bytes` bytes of `file` from `at` on, so that a full disk
/// refuses them before one is written. The file's bytes and its length stay as they are.
///
/// Reserves nothing on macOS and on a filesystem that cannot: there, a write may fail halfway.
///
/// # Errors
///
/// Returns the disk's error.
pub(crate) fn reserve(file: &File, at: u64, bytes: u64) -> io::Result<()> {
    #[cfg(any(test, feature = "test-utils"))]
    cut::room()?;
    #[cfg(target_os = "linux")]
    match rustix::fs::fallocate(file, rustix::fs::FallocateFlags::KEEP_SIZE, at, bytes) {
        Ok(()) | Err(rustix::io::Errno::OPNOTSUPP) => {}
        Err(error) => return Err(error.into()),
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (file, at, bytes);
    Ok(())
}

/// Writes `bytes` to `file` from `at` on. The disk holds them once the file is [synced](sync).
///
/// # Errors
///
/// Returns the disk's error, after which the file may hold some of them. A full disk may refuse
/// even the bytes that it holds, where it writes them in another place.
pub(crate) fn write(file: &File, at: u64, bytes: &[u8]) -> io::Result<()> {
    #[cfg(any(test, feature = "test-utils"))]
    cut::room()?;
    file.write_all_at(bytes, at)?;
    #[cfg(any(test, feature = "test-utils"))]
    cut::rewritten(file, at, bytes)?;
    Ok(())
}

/// Returns once the bytes of `file` are on the disk.
///
/// # Errors
///
/// Returns the disk's error, after which what of them it holds is unknown.
pub(crate) fn sync(file: &File) -> io::Result<()> {
    #[cfg(any(test, feature = "test-utils"))]
    cut::step().or_else(|error| cut::lost(file).and(Err(error)))?;
    file.sync_data()?;
    #[cfg(any(test, feature = "test-utils"))]
    cut::synced(file)?;
    Ok(())
}

/// Names `from`, whose bytes are on the disk, `to`, in place of the file of that name if there is
/// one, and returns once the name is on the disk. A file is under its new name whole, or not at
/// all.
///
/// # Errors
///
/// Returns the disk's error.
pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    let directory = to.parent().expect("a file is in a directory");
    list(directory)
}

/// Returns once the names in `directory` are on the disk.
///
/// # Errors
///
/// Returns the disk's error.
pub(crate) fn list(directory: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "test-utils"))]
    cut::step()?;
    File::open(directory)?.sync_all()?;
    #[cfg(any(test, feature = "test-utils"))]
    cut::listed(directory)?;
    Ok(())
}

/// What a power cut leaves: the bytes of each file as it was last synced, under the names its
/// directory had when it was, from when a test begins to [`record`](cut::record) them. The bytes a
/// failed sync was for are 0 until they are written again. A file it syncs is open for reading too.
#[cfg(any(test, feature = "test-utils"))]
pub mod cut {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs::{self, File};
    use std::io;
    use std::ops::Range;
    use std::os::unix::fs::{FileExt as _, MetadataExt as _};
    use std::path::{Path, PathBuf};

    /// The names of a directory, each with its file's inode.
    type Names = BTreeMap<OsString, u64>;

    thread_local! {
        /// Whether what this thread syncs is recorded.
        static RECORDS: Cell<bool> = const { Cell::new(false) };
        /// The bytes of each file synced on this thread, by inode.
        static BYTES: RefCell<BTreeMap<u64, Vec<u8>>> = RefCell::default();
        /// The part of each file that a failed sync on this thread was for, by inode, until it is
        /// written again.
        static LOST: RefCell<BTreeMap<u64, Range<usize>>> = RefCell::default();
        /// The names of each directory synced on this thread.
        static NAMES: RefCell<BTreeMap<PathBuf, Names>> = RefCell::default();
        /// The number of steps on this thread until one fails, if one does.
        static FAILS: Cell<Option<usize>> = const { Cell::new(None) };
        /// Whether the disk is full for this thread.
        static FULL: Cell<bool> = const { Cell::new(false) };
    }

    /// Forgets what this thread has synced, and records what it syncs from now on, for [`power`].
    pub fn record() {
        BYTES.take();
        LOST.take();
        NAMES.take();
        RECORDS.set(true);
    }

    /// [Records](record) from now on, where `directory` was just written from outside and is on the disk
    /// as it is. Its files have other inodes than before, and what is recorded goes by them.
    ///
    /// # Panics
    ///
    /// Panics if a file cannot be read.
    pub fn record_from(directory: &Path) {
        record();
        written(directory).expect("read");
    }

    /// Records the names in `directory` and below it, and the bytes of each file.
    fn written(directory: &Path) -> io::Result<()> {
        listed(directory)?;
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.is_dir() {
                written(&path)?;
            } else {
                synced(&File::open(path)?)?;
            }
        }
        Ok(())
    }

    /// Makes the step after the next `steps` on this thread fail, and each after it.
    pub fn fail(steps: usize) {
        FAILS.set(Some(steps));
    }

    /// Makes no step on this thread fail.
    pub fn succeed() {
        FAILS.set(None);
    }

    /// Makes the disk full for this thread, or not: it takes no byte, and syncs those it took.
    pub fn full(full: bool) {
        FULL.set(full);
    }

    /// Fails if the disk is [full].
    pub(super) fn room() -> io::Result<()> {
        match FULL.get() {
            true => Err(io::ErrorKind::StorageFull.into()),
            false => Ok(()),
        }
    }

    /// Fails if this step is one that [`fail`] makes fail.
    pub(super) fn step() -> io::Result<()> {
        match FAILS.get() {
            Some(0) => Err(io::Error::other("the disk failed")),
            Some(steps) => {
                FAILS.set(Some(steps - 1));
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Forgets the file that had the inode of `file` before it.
    pub(super) fn created(file: &File) -> io::Result<()> {
        let inode = file.metadata()?.ino();
        BYTES.with_borrow_mut(|synced| synced.remove(&inode));
        LOST.with_borrow_mut(|lost| lost.remove(&inode));
        Ok(())
    }

    /// Records that `bytes` were written to `file` from `at` on: the next sync is for them.
    pub(super) fn rewritten(file: &File, at: u64, bytes: &[u8]) -> io::Result<()> {
        let inode = file.metadata()?.ino();
        let at = usize::try_from(at).expect("a small file");
        let holds = |lost: &Range<usize>| at <= lost.start && lost.end <= at + bytes.len();
        LOST.with_borrow_mut(|lost| lost.retain(|other, lost| *other != inode || !holds(lost)));
        Ok(())
    }

    /// Records that a sync of `file` failed: the disk lacks what is past its last sync.
    pub(super) fn lost(file: &File) -> io::Result<()> {
        let metadata = file.metadata()?;
        let end = usize::try_from(metadata.len()).expect("a small file");
        let held = BYTES.with_borrow(|synced| synced.get(&metadata.ino()).map_or(0, Vec::len));
        LOST.with_borrow_mut(|lost| lost.insert(metadata.ino(), held..end));
        Ok(())
    }

    /// Records the bytes of `file`, if this thread [records](record).
    pub(super) fn synced(file: &File) -> io::Result<()> {
        if !RECORDS.get() {
            return Ok(());
        }
        let metadata = file.metadata()?;
        let mut bytes = vec![0; usize::try_from(metadata.len()).expect("a small file")];
        file.read_exact_at(&mut bytes, 0)?;
        if let Some(lost) = LOST.with_borrow(|lost| lost.get(&metadata.ino()).cloned()) {
            bytes[lost].fill(0);
        }
        BYTES.with_borrow_mut(|synced| synced.insert(metadata.ino(), bytes));
        Ok(())
    }

    /// Records the names in `directory`, if this thread [records](record).
    pub(super) fn listed(directory: &Path) -> io::Result<()> {
        if !RECORDS.get() {
            return Ok(());
        }
        let mut names = Names::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            names.insert(entry.file_name(), entry.metadata()?.ino());
        }
        NAMES.with_borrow_mut(|listed| listed.insert(directory.to_owned(), names));
        Ok(())
    }

    /// Writes to `to` what a power cut now leaves of `directory`: a file that was never synced is
    /// there empty, and a name that its directory did not have when it was synced is not.
    ///
    /// # Panics
    ///
    /// Panics if this thread does not [record](record) what it syncs, or a file cannot be written.
    pub fn power(directory: &Path, to: &Path) {
        assert!(RECORDS.get(), "what is synced is recorded");
        fs::create_dir_all(to).expect("a directory");
        let names = NAMES.with_borrow(|listed| listed.get(directory).cloned());
        for (name, inode) in names.unwrap_or_default() {
            let (from, to) = (directory.join(&name), to.join(&name));
            if from.is_dir() {
                power(&from, &to);
                continue;
            }
            let bytes = BYTES.with_borrow(|synced| synced.get(&inode).cloned());
            fs::write(to, bytes.unwrap_or_default()).expect("written");
        }
    }
}
