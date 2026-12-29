//! The files in the storage.
//!
//! | Path | Contents |
//! |---|---|
//! | `log/<position>` | a [`File`] of the log |
//! | `blob/<digest>` | a blob |
//!
//! A file of the log begins with a header of 16 bytes, with numbers in network byte order:
//!
//! | Bytes | Contents |
//! |---|---|
//! | 6 | `locket` |
//! | 1 | the version of the format, 1 |
//! | 1 | the compression, 1 for zstd |
//! | 4 | the length of what follows the header |
//! | 4 | the CRC-32C of the other bytes of the file |
//!
//! The rest is the compressed postcard encoding of the [`File`].

use std::{io, pin::pin, str::FromStr, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{
    StreamExt as _, TryStreamExt as _,
    future::ready,
    stream::{self, try_unfold},
};
use locket_core::{Author, Digest, Encoded, Position};
use locket_protocol::log::File;
use object_store::{
    Error::{AlreadyExists, NotFound, PermissionDenied, Unauthenticated},
    GetOptions, ObjectMeta, ObjectStore, ObjectStoreExt as _, PutMode,
    buffered::BufWriter,
    path::Path,
};
use serde::{Deserialize, Serialize};
use tokio::{
    fs,
    io::{AsyncRead, AsyncSeekExt as _, AsyncWriteExt as _, copy},
    time::sleep,
};
use tokio_util::io::{InspectReader, StreamReader};

pub(crate) type Storage = Arc<dyn ObjectStore>;

/// The part of an event that the log does not interpret.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Value {
    pub(crate) value: Option<Encoded>,
    pub(crate) author: Author,
}

/// The format of a file: the name, the version and the compression.
const FORMAT: &[u8] = b"locket\x01\x01";

pub(crate) fn encode(file: &File<Value>) -> Bytes {
    let contents = postcard::to_stdvec(file).expect("a file can be encoded");
    let contents = zstd::encode_all(&contents[..], 0).expect("memory can be written");
    let length = u32::try_from(contents.len()).expect("a file is smaller than 4 GiB");
    let start = [FORMAT, &length.to_be_bytes()].concat();
    let checksum = crc32c::crc32c_append(crc32c::crc32c(&start), &contents);
    [&start, &checksum.to_be_bytes()[..], &contents].concat().into()
}

/// Returns the file, or what is wrong with it.
fn decode(bytes: &[u8]) -> Result<File<Value>, Box<dyn std::error::Error>> {
    let (start, rest) = bytes.split_at_checked(12).ok_or("it is too short")?;
    let (checksum, contents) = rest.split_at_checked(4).ok_or("it is too short")?;
    if !start.starts_with(FORMAT) {
        return Err(format!("it has the unknown format `{}`", start[..8].escape_ascii()).into());
    }
    let expected = crc32c::crc32c_append(crc32c::crc32c(start), contents);
    if start[8..] != u32::try_from(contents.len())?.to_be_bytes()
        || checksum != expected.to_be_bytes()
    {
        return Err("its checksum is wrong".into());
    }
    Ok(postcard::from_bytes(&zstd::decode_all(contents)?)?)
}

/// Returns the path of a file of the log. The order of the paths is that of the positions.
pub(crate) fn log(name: Position) -> Path {
    Path::from_iter(["log", &format!("{:020}", u64::from(name))])
}

pub(crate) fn blob(digest: Digest) -> Path {
    Path::from_iter(["blob", &digest.to_string()])
}

/// Returns the files in a directory by their names.
pub(crate) async fn list<T: FromStr, C: Default + Extend<(T, ObjectMeta)>>(
    storage: &Storage,
    directory: &str,
) -> io::Result<C> {
    let files = storage.list(Some(&Path::from(directory))).try_filter_map(async |file| {
        let name = file.location.filename().and_then(|name| name.parse().ok());
        Ok(name.zip(Some(file)))
    });
    Ok(files.try_collect().await?)
}

/// Reads a file of the log, or returns `None` if it does not exist.
pub(crate) async fn read(storage: &Storage, name: Position) -> io::Result<Option<File<Value>>> {
    let bytes = match storage.get(&log(name)).await {
        Err(NotFound { .. }) => return Ok(None),
        file => file?.bytes().await?,
    };
    let file = decode(&bytes);
    file.map(Some).map_err(|error| io::Error::other(format!("`{}`: {error}", log(name))))
}

/// Creates a file of the log, or returns `false` if it exists.
pub(crate) async fn create(
    storage: &Storage,
    name: Position,
    file: &File<Value>,
) -> io::Result<bool> {
    let (path, bytes) = (log(name), encode(file));
    retry(|| async {
        match storage.put_opts(&path, bytes.clone().into(), PutMode::Create.into()).await {
            Err(AlreadyExists { .. }) => Ok(false),
            result => Ok(result.map(|_| true)?),
        }
    })
    .await
}

/// Deletes files that may not exist.
pub(crate) async fn delete(storage: &Storage, paths: impl Iterator<Item = Path>) -> io::Result<()> {
    let paths = Vec::from_iter(paths);
    retry(|| async {
        let deleted = storage.delete_stream(stream::iter(paths.clone()).map(Ok).boxed());
        let failed = deleted.filter(|it| ready(!matches!(it, Ok(_) | Err(NotFound { .. }))));
        Ok(failed.try_for_each(|_| ready(Ok(()))).await?)
    })
    .await
}

/// Writes a file, in several requests if it is large.
pub(crate) async fn write(
    storage: &Storage,
    path: Path,
    mut contents: impl AsyncRead + Unpin,
) -> io::Result<()> {
    let mut file = BufWriter::new(Arc::clone(storage), path);
    copy(&mut contents, &mut file).await?;
    file.shutdown().await
}

/// Repeats a request until it succeeds, unless the storage denies it.
pub(crate) async fn retry<T, F: Future<Output = io::Result<T>>>(
    request: impl Fn() -> F,
) -> io::Result<T> {
    loop {
        let result = request().await;
        let error = result.as_ref().err().and_then(io::Error::get_ref);
        match error.map(|error| error.downcast_ref()) {
            None | Some(Some(PermissionDenied { .. } | Unauthenticated { .. })) => return result,
            Some(_) => sleep(Duration::from_secs(1)).await,
        }
    }
}

/// Reads contents to their end into a temporary file, and returns their digest.
pub(crate) async fn receive(contents: impl AsyncRead) -> io::Result<(Digest, fs::File)> {
    let mut hasher = blake3::Hasher::new();
    let mut file = fs::File::from_std(tempfile::tempfile()?);
    let contents = InspectReader::new(contents, |part| {
        hasher.update(part);
    });
    copy(&mut pin!(contents), &mut file).await?;
    Ok((hasher.finalize().into(), file))
}

/// Stores a blob.
pub(crate) async fn store(storage: &Storage, digest: Digest, file: fs::File) -> io::Result<()> {
    retry(|| async {
        let mut contents = file.try_clone().await?;
        contents.rewind().await?;
        write(storage, blob(digest), contents).await
    })
    .await
}

/// Returns the contents of a blob from a byte on, or `None` if the storage does not have it.
///
/// Contents that end early are `UnexpectedEof`, and complete ones without the digest `InvalidData`.
pub(crate) async fn load(
    storage: &Storage,
    digest: Digest,
    offset: u64,
) -> Option<impl AsyncRead + Send + use<>> {
    let path = blob(digest);
    let parts = retry(|| async {
        let size = match storage.head(&path).await {
            Err(NotFound { .. }) => return Ok(None),
            file => file?.size,
        };
        if offset >= size {
            return Ok(Some((stream::empty().boxed(), 0)));
        }
        let options = GetOptions { range: Some((offset..size).into()), ..GetOptions::default() };
        let parts = storage.get_opts(&path, options).await?.into_stream();
        Ok(Some((parts.map_err(io::Error::from).boxed(), size - offset)))
    });
    let failed = |error| Some((stream::once(ready(Err(error))).boxed(), 0));
    let (parts, length) = parts.await.unwrap_or_else(failed)?;
    let hasher = (offset == 0).then(blake3::Hasher::new);
    let state = (parts, length, hasher);
    let parts = try_unfold(state, move |(mut parts, mut length, mut hasher)| async move {
        let part = parts.try_next().await?;
        match (&part, &mut hasher) {
            (Some(part), hasher) => {
                length = length.saturating_sub(part.len() as u64);
                hasher.as_mut().map(|hasher| hasher.update(part));
            }
            (None, _) if length > 0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            (None, Some(hasher)) if Digest::from(hasher.finalize()) != digest => {
                let message = format!("the blob {digest} is damaged");
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            _ => {}
        }
        Ok(part.map(|part| (part, (parts, length, hasher))))
    });
    Some(StreamReader::new(parts))
}
