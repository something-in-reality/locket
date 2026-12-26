//! The blobs, each an object `blobs/<digest>`.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{self, Cursor},
    pin::pin,
    sync::Arc,
};

use futures::TryStreamExt as _;
use jiff::{SignedDuration, Timestamp};
use locket_core::{Digest, Key};
use slatedb::object_store::{
    Error::NotFound, ObjectStore, ObjectStoreExt as _, buffered::BufWriter, path::Path,
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _, copy},
    sync::Mutex,
};
use tokio_util::{
    either::Either,
    io::{InspectReader, StreamReader},
};

use crate::{Error, events::Events};

type Storage = Arc<dyn ObjectStore>;

/// The blobs in the storage. The value is `false` if the blob can have expired: it was stored more
/// than 30 days ago, and has not been stored or referenced since the log was opened.
pub(crate) type Blobs = BTreeMap<Digest, bool>;

/// The time that a blob is retained after the last current event that references it.
pub(crate) const RETENTION: SignedDuration = SignedDuration::from_hours(30 * 24);

fn path(digest: Digest) -> Path {
    Path::from_iter(["blobs", &digest.to_string()])
}

/// The contents of a blob: in memory if they are shorter than [`IN_MEMORY`], or else in a temporary
/// file.
pub(crate) type Contents = Either<Cursor<Vec<u8>>, File>;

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
        let mut file = File::from_std(tempfile::tempfile()?);
        file.write_all(&start).await?;
        copy(&mut contents, &mut file).await?;
        file.rewind().await?;
        Either::Right(file)
    };
    Ok((hasher.finalize().into(), received))
}

/// Writes a blob to the storage.
pub(crate) async fn write(
    storage: &Storage,
    digest: Digest,
    mut contents: Contents,
) -> io::Result<()> {
    let mut object = BufWriter::new(Arc::clone(storage), path(digest));
    copy(&mut contents, &mut object).await?;
    object.shutdown().await
}

/// Returns the contents of a blob, or `None` if the storage does not have it.
pub(crate) async fn read(storage: &Storage, digest: Digest) -> io::Result<Option<Contents>> {
    let object = match storage.get(&path(digest)).await {
        Err(NotFound { .. }) => return Ok(None),
        object => object?.into_stream().map_err(io::Error::from),
    };
    let (received, contents) = receive(StreamReader::new(object)).await?;
    Ok((received == digest).then_some(contents))
}

/// Lists the blobs. Those that were stored after `start` can't have expired.
pub(crate) async fn list(storage: &Storage, start: Timestamp) -> io::Result<Blobs> {
    let objects = storage.list(Some(&Path::from("blobs"))).map_err(io::Error::from);
    let blobs = objects.try_filter_map(async |object| {
        let digest = object.location.filename().and_then(|name| name.parse().ok());
        let is_used = object.last_modified.timestamp_millis() > start.as_millisecond();
        Ok(digest.map(|digest| (blake3::Hash::into(digest), is_used)))
    });
    blobs.try_collect().await
}

/// Deletes the blobs that no current event has referenced since `start`.
pub(crate) async fn expire(
    storage: &Storage,
    events: &Events,
    blobs: &Mutex<Blobs>,
    start: Timestamp,
) -> Result<(), Error> {
    let (mut current, mut referenced) = (HashMap::new(), BTreeSet::new());
    let mut position = 0.into();
    loop {
        let page = events.following(&[Key::ALL], position).await?;
        if page.events.is_empty() {
            break;
        }
        position = page.position;
        for event in page.events {
            let blobs = event.value.map_or_default(|value| value.blobs().clone());
            if let Some(superseded) = current.insert(event.key, blobs)
                && event.time > start
            {
                referenced.extend(superseded);
            }
        }
    }
    referenced.extend(current.into_values().flatten());
    let stored: Vec<_> = blobs.lock().await.keys().copied().collect();
    for digest in stored.into_iter().filter(|digest| !referenced.contains(digest)) {
        // An append or a new copy of the blob waits until the old one is deleted.
        let mut blobs = blobs.lock().await;
        if blobs.get(&digest) == Some(&false) {
            storage.delete(&path(digest)).await.map_err(io::Error::from)?;
            blobs.remove(&digest);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use locket_core::{Author, Batch, Record};
    use serde::{Deserialize, Serialize};
    use tokio::time::sleep;

    use super::*;

    #[derive(Serialize, Deserialize)]
    struct Photo(Digest);

    impl Record for Photo {
        const TYPE: &'static str = "photo@1";
    }

    // r[log.retention]
    #[tokio::test]
    async fn a_blob_is_retained_for_30_days_after_its_last_event() {
        let storage = crate::storage("memory:///", None).unwrap();
        let events = Events::open(Arc::clone(&storage)).await.unwrap();
        for contents in ["unused", "superseded", "current"] {
            let (digest, file) = receive(contents.as_bytes()).await.unwrap();
            write(&storage, digest, file).await.unwrap();
        }
        let digest = |contents: &[u8]| Digest::from(blake3::hash(contents));
        let publish = async |contents: &[u8], blobs: &mut Blobs| {
            // The time of an event is in milliseconds.
            sleep(Duration::from_millis(2)).await;
            let mut batch = Batch::after(events.current(&[]).await.unwrap().position);
            batch.publish("beach", Some(&Photo(digest(contents))));
            events.append(batch, Author::Locket, blobs).await.unwrap().unwrap();
        };
        let mut blobs = list(&storage, Timestamp::now()).await.unwrap();
        publish(b"superseded", &mut blobs).await;
        let stored = Timestamp::now();
        publish(b"current", &mut blobs).await;
        let superseded = Timestamp::now();

        // The blobs when the log is opened 30 days after `start`.
        let retained = async |start, used: Option<&[u8]>| {
            let mut blobs = list(&storage, start).await.unwrap();
            if let Some(contents) = used {
                publish(contents, &mut blobs).await;
            }
            let blobs = Mutex::new(blobs);
            expire(&storage, &events, &blobs, start).await.unwrap();
            blobs.into_inner().into_keys().collect::<BTreeSet<_>>()
        };
        let [unused, first, last] = [&b"unused"[..], b"superseded", b"current"].map(digest);
        assert_eq!(retained(superseded - RETENTION, None).await, [unused, first, last].into());
        assert_eq!(retained(stored, None).await, [first, last].into());
        // An event that is appended before the task ends keeps its blob.
        let now = Timestamp::now();
        assert_eq!(retained(now, Some(b"superseded")).await, [first, last].into());
        assert_eq!(retained(Timestamp::now(), None).await, [first].into());
        assert!(read(&storage, last).await.unwrap().is_none());
        assert!(read(&storage, first).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_blob_is_loaded_from_memory_or_a_file() {
        let storage = crate::storage("memory:///", None).unwrap();
        for size in [IN_MEMORY - 1, IN_MEMORY, IN_MEMORY + 1] {
            let expected = vec![7; usize::try_from(size).unwrap()];
            let (digest, contents) = receive(&expected[..]).await.unwrap();
            assert_eq!(digest, blake3::hash(&expected).into());
            write(&storage, digest, contents).await.unwrap();
            let mut stored = Vec::new();
            let mut contents = read(&storage, digest).await.unwrap().unwrap();
            contents.read_to_end(&mut stored).await.unwrap();
            assert!(stored == expected);
        }
    }

    #[tokio::test]
    async fn a_damaged_blob_is_missing() {
        let storage = crate::storage("memory:///", None).unwrap();
        let (digest, _) = receive(&b"contents"[..]).await.unwrap();
        storage.put(&path(digest), "contentz".into()).await.unwrap();
        assert!(read(&storage, digest).await.unwrap().is_none());
    }
}
