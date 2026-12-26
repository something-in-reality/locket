//! The blobs, each an object `blobs/<digest>`.

use std::{
    collections::{BTreeSet, HashMap},
    io,
    pin::pin,
    sync::Arc,
};

use futures::{StreamExt as _, TryStreamExt as _};
use jiff::{SignedDuration, Timestamp};
use locket_core::{Digest, Key};
use slatedb::object_store::{
    Error::NotFound, ObjectStore, ObjectStoreExt as _, buffered::BufWriter, path::Path,
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncSeekExt as _, AsyncWriteExt as _, copy},
};
use tokio_util::io::{InspectReader, StreamReader};

use crate::{Error, events::Events};

/// The time that a blob is retained after the last current event that references it.
const RETENTION: SignedDuration = SignedDuration::from_hours(30 * 24);

fn path(digest: Digest) -> Path {
    Path::from_iter(["blobs", &digest.to_string()])
}

/// Reads `contents` into a temporary file, and returns their digest and the file.
pub(crate) async fn receive(contents: impl AsyncRead) -> io::Result<(Digest, File)> {
    let mut file = File::from_std(tempfile::tempfile()?);
    let mut hasher = blake3::Hasher::new();
    let contents = pin!(contents);
    let mut contents = InspectReader::new(contents, |bytes| {
        hasher.update(bytes);
    });
    copy(&mut contents, &mut file).await?;
    file.rewind().await?;
    Ok((hasher.finalize().into(), file))
}

/// Writes a blob to the storage.
pub(crate) async fn write(
    storage: &Arc<dyn ObjectStore>,
    digest: Digest,
    mut contents: File,
) -> io::Result<()> {
    let mut object = BufWriter::new(Arc::clone(storage), path(digest));
    copy(&mut contents, &mut object).await?;
    object.shutdown().await
}

/// Returns the contents of a blob, or `None` if the storage does not have it.
pub(crate) async fn read(
    storage: &Arc<dyn ObjectStore>,
    digest: Digest,
) -> io::Result<Option<impl AsyncRead + Send + use<>>> {
    match storage.get(&path(digest)).await {
        Ok(object) => Ok(Some(StreamReader::new(object.into_stream().map_err(io::Error::from)))),
        Err(NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Deletes the blobs that no current event has referenced for the last 30 days, and returns the
/// others.
pub(crate) async fn retain(
    storage: &Arc<dyn ObjectStore>,
    events: &Events,
    now: Timestamp,
) -> Result<BTreeSet<Digest>, Error> {
    let start = now - RETENTION;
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

    let objects = storage.list(Some(&Path::from("blobs"))).map_err(io::Error::from);
    let (mut stored, mut expired) = (BTreeSet::new(), Vec::new());
    for object in objects.try_collect::<Vec<_>>().await? {
        let Some(digest) = object.location.filename().and_then(|name| name.parse().ok()) else {
            continue;
        };
        let digest = blake3::Hash::into(digest);
        if referenced.contains(&digest)
            || object.last_modified.timestamp_millis() > start.as_millisecond()
        {
            stored.insert(digest);
        } else {
            expired.push(Ok(object.location));
        }
    }
    let expired = futures::stream::iter(expired).boxed();
    storage.delete_stream(expired).try_collect::<Vec<_>>().await.map_err(io::Error::from)?;
    Ok(stored)
}
