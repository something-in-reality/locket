//! What makes bytes on the host's disk survive a power cut: a file's bytes once it is
//! [synced](sync), and its name once its directory is. A test records both, reconstructs the
//! directory as a power cut leaves it, and makes a step fail.

use std::fs::{self, File};
use std::io;
use std::path::Path;

/// Returns once the bytes of `file` are on the disk.
///
/// # Errors
///
/// Returns the disk's error, after which what of them it holds is unknown.
pub(crate) fn sync(file: &File) -> io::Result<()> {
    #[cfg(any(test, feature = "test-utils"))]
    cut::step()?;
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
/// directory had when it was, from when a test begins to [`record`](cut::record) them. A file it
/// syncs is open for reading too.
#[cfg(any(test, feature = "test-utils"))]
pub mod cut {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs::{self, File};
    use std::io;
    use std::os::unix::fs::{FileExt as _, MetadataExt as _};
    use std::path::{Path, PathBuf};

    /// The names of a directory, each with its file's inode.
    type Names = BTreeMap<OsString, u64>;

    thread_local! {
        /// Whether what this thread syncs is recorded.
        static RECORDS: Cell<bool> = const { Cell::new(false) };
        /// The bytes of each file synced on this thread, by inode.
        static BYTES: RefCell<BTreeMap<u64, Vec<u8>>> = RefCell::default();
        /// The names of each directory synced on this thread.
        static NAMES: RefCell<BTreeMap<PathBuf, Names>> = RefCell::default();
        /// The number of steps on this thread until one fails, if one does.
        static FAILS: Cell<Option<usize>> = const { Cell::new(None) };
    }

    /// Forgets what this thread has synced, and records what it syncs from now on, for [`power`].
    pub fn record() {
        BYTES.take();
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

    /// Records the bytes of `file`, if this thread [records](record).
    pub(super) fn synced(file: &File) -> io::Result<()> {
        if !RECORDS.get() {
            return Ok(());
        }
        let metadata = file.metadata()?;
        let mut bytes = vec![0; usize::try_from(metadata.len()).expect("a small file")];
        file.read_exact_at(&mut bytes, 0)?;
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
