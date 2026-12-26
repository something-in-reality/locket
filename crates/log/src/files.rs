//! The files in the storage.
//!
//! | Path | Contents |
//! |---|---|
//! | `log/<number>` | the events that one write has made durable |
//! | `snapshot/<number>` | the events that were kept, up to this write |
//! | `blobs/<digest>` | a blob |
//!
//! A process creates each file in `log` only if it does not exist. It begins with an empty file, so the
//! process that had opened the log before can't create its next one. An empty file is never deleted.

use std::{
    io::{self, Cursor},
    pin::pin,
    str::FromStr,
    sync::Arc,
    time::Duration,
};

use futures::{StreamExt as _, TryStreamExt as _, stream};
use locket_core::Digest;
use object_store::{
    Error::{AlreadyExists, NotFound, PermissionDenied, Unauthenticated},
    ObjectMeta, ObjectStore, ObjectStoreExt as _, PutMode,
    buffered::BufWriter,
    path::Path,
};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _, copy},
    time::sleep,
};
use tokio_util::{
    either::Either,
    io::{InspectReader, StreamReader},
};

use crate::events::{Events, File};

pub(crate) type Storage = Arc<dyn ObjectStore>;

/// The files in `log`, for the one process that creates them.
pub(crate) struct Files {
    storage: Storage,
    writer: u128,
    /// The number of the last file.
    pub(crate) number: u64,
}

impl Files {
    /// Reads the last snapshot and the files after it, creates the next file, and reads those that
    /// another process has created meanwhile.
    ///
    /// An error in a file is returned before the storage is changed.
    pub(crate) async fn open(storage: Storage, events: &mut Events) -> io::Result<Self> {
        let snapshots = list::<u64>(&storage, "snapshot", 0).await?;
        let snapshot = snapshots.iter().map(|(number, _)| *number).max();
        let mut files = Self { storage, writer: rand::random(), number: snapshot.unwrap_or(0) };
        let mut paths = Vec::from_iter(snapshot.map(|number| path("snapshot", number)));
        for has_read in [false, true] {
            let first = files.number;
            let listed = list::<u64>(&files.storage, "log", first).await?;
            files.number = listed.iter().map(|(number, _)| *number).max().unwrap_or(first);
            // An empty file. The process that has the log can create files until it exists.
            while has_read && !files.put(Vec::new()).await? {}
            paths.extend((first + 1..=files.number).map(|number| path("log", number)));
            let mut read =
                stream::iter(paths.drain(..)).map(|path| read(&files.storage, path)).buffered(64);
            while let Some(file) = read.try_next().await? {
                events.extend(file);
            }
        }
        Ok(files)
    }

    /// Creates the next file, or returns `false` if it exists.
    async fn put(&mut self, file: Vec<u8>) -> object_store::Result<bool> {
        let path = path("log", self.number + 1);
        let created = match self.storage.put_opts(&path, file.into(), PutMode::Create.into()).await
        {
            Err(AlreadyExists { .. }) => false,
            result => result.map(|_| true)?,
        };
        self.number += 1;
        Ok(created)
    }

    /// Creates the next file, or returns `false` if another process has created it.
    pub(crate) async fn create(&mut self, file: &mut File) -> io::Result<bool> {
        file.writer = self.writer;
        loop {
            match self.put(encode(file)).await {
                Ok(true) => return Ok(true),
                Ok(false) => break,
                Err(error @ (PermissionDenied { .. } | Unauthenticated { .. })) => Err(error)?,
                Err(_) => sleep(Duration::from_secs(1)).await,
            }
        }
        // The answer to an earlier request can be lost.
        Ok(read(&self.storage, path("log", self.number)).await?.writer == self.writer)
    }

    /// Returns whether another process has opened the log.
    pub(crate) async fn is_replaced(&self) -> bool {
        self.storage.head(&path("log", self.number + 1)).await.is_ok()
    }
}

pub(crate) fn encode(file: &File) -> Vec<u8> {
    postcard::to_stdvec(file).expect("an event can be encoded")
}

async fn read(storage: &Storage, path: Path) -> io::Result<File> {
    let file = storage.get(&path).await?.bytes().await?;
    if file.is_empty() {
        return Ok(File::default());
    }
    postcard::from_bytes(&file).map_err(io::Error::other)
}

pub(crate) fn path(directory: &str, number: u64) -> Path {
    Path::from_iter([directory, &format!("{number:020}")])
}

pub(crate) fn blob(digest: Digest) -> Path {
    Path::from_iter(["blobs", &digest.to_string()])
}

/// Returns the files in a directory by their names, those in `log` and `snapshot` after `number`.
pub(crate) async fn list<T: FromStr>(
    storage: &Storage,
    directory: &str,
    number: u64,
) -> io::Result<Vec<(T, ObjectMeta)>> {
    let files = storage.list_with_offset(Some(&Path::from(directory)), &path(directory, number));
    let files = files.try_filter_map(async |file| {
        let name = file.location.filename().and_then(|name| name.parse().ok());
        Ok(name.zip(Some(file)))
    });
    Ok(files.try_collect().await?)
}

/// The contents of a blob: in memory if they are shorter than [`IN_MEMORY`], or else in a temporary
/// file.
pub(crate) type Contents = Either<Cursor<Vec<u8>>, fs::File>;

const IN_MEMORY: u64 = 1 << 20;

/// Reads `contents` to their end, and returns them with their digest.
pub(crate) async fn receive(contents: impl AsyncRead) -> io::Result<(Digest, Contents)> {
    let mut hasher = blake3::Hasher::new();
    let contents = pin!(contents);
    let mut contents = InspectReader::new(contents, |bytes| {
        hasher.update(bytes);
    });
    let mut start = Vec::new();
    let length = (&mut contents).take(IN_MEMORY).read_to_end(&mut start).await?;
    let received = if (length as u64) < IN_MEMORY {
        Either::Left(Cursor::new(start))
    } else {
        let mut file = fs::File::from_std(tempfile::tempfile()?);
        file.write_all(&start).await?;
        copy(&mut contents, &mut file).await?;
        file.rewind().await?;
        Either::Right(file)
    };
    Ok((hasher.finalize().into(), received))
}

/// Writes a file, in several requests if it is large.
pub(crate) async fn write(storage: &Storage, path: Path, mut contents: Contents) -> io::Result<()> {
    let mut file = BufWriter::new(Arc::clone(storage), path);
    copy(&mut contents, &mut file).await?;
    file.shutdown().await
}

/// Returns the contents of a blob, or `None` if the storage does not have it.
pub(crate) async fn read_blob(storage: &Storage, digest: Digest) -> io::Result<Option<Contents>> {
    let file = match storage.get(&blob(digest)).await {
        Err(NotFound { .. }) => return Ok(None),
        file => file?.into_stream().map_err(io::Error::from),
    };
    let (received, contents) = receive(StreamReader::new(file)).await?;
    Ok((received == digest).then_some(contents))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_blob_is_loaded_from_memory_or_a_file() {
        let storage = crate::storage("memory:///", None).unwrap();
        for size in [IN_MEMORY - 1, IN_MEMORY, IN_MEMORY + 1] {
            let expected = vec![7; usize::try_from(size).unwrap()];
            let (digest, contents) = receive(&expected[..]).await.unwrap();
            assert_eq!(digest, blake3::hash(&expected).into());
            write(&storage, blob(digest), contents).await.unwrap();
            let mut stored = Vec::new();
            let mut contents = read_blob(&storage, digest).await.unwrap().unwrap();
            contents.read_to_end(&mut stored).await.unwrap();
            assert!(stored == expected);
        }
    }

    #[tokio::test]
    async fn a_damaged_blob_is_missing() {
        let storage = crate::storage("memory:///", None).unwrap();
        let (digest, _) = receive(&b"contents"[..]).await.unwrap();
        storage.put(&blob(digest), "contentz".into()).await.unwrap();
        assert!(read_blob(&storage, digest).await.unwrap().is_none());
    }
}
