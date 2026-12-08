//! Store paths between nix's store and `blob`: NARs, closures and exports.
//!
//! Content moves in ranges of at most [`CHUNK`] bytes, and is never held whole: a NAR streams
//! from `blob` into the daemon, and from the daemon into `blob`.

use std::io;

use futures::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};
use futures::stream::{self, TryStreamExt as _};
use locket::blob::{CHUNK, Request, Response};
use locket::nix::{CLOSURE, NAR, StorePath};
use locket::{Blob, Client, Hash};

use crate::closure;
use crate::daemon::Daemon;
use crate::error::{Error, Result};
use crate::export;
use crate::nar::{Node, Parser};
use crate::path_info::PathInfo;

/// Returns a reader of `len` bytes of the blob `hash` from `offset`, each range read as it is
/// needed.
///
/// The reader fails with the [`locket::Error`] of a failed request as its source.
pub fn reader<C: Client>(
    client: &C,
    hash: Hash,
    offset: u64,
    len: u64,
) -> impl AsyncRead + Unpin + '_ {
    let end = offset + len;
    let ranges = stream::try_unfold(offset, move |offset| async move {
        if offset >= end {
            return Ok(None);
        }
        let len = u32::try_from(end - offset).map_or(CHUNK, |left| left.min(CHUNK));
        match client.send(&Request::Read { hash, offset, len }).await {
            Ok(Response::Bytes(bytes)) if !bytes.is_empty() => {
                let next = offset + bytes.len() as u64;
                Ok(Some((bytes, next)))
            }
            Ok(_) => Err(io::Error::other(unexpected())),
            Err(error) => Err(io::Error::other(error)),
        }
    });
    Box::pin(ranges).into_async_read()
}

/// Adds what `content` reads to `blob` as `media_type`, and returns its blob.
///
/// # Errors
///
/// Returns [`Error::Locket`] where a request of `blob` fails, and [`Error::Source`] where
/// `content` fails to read.
pub async fn add(
    client: &impl Client,
    media_type: &str,
    mut content: impl AsyncRead + Unpin,
) -> Result<Blob> {
    let Response::Upload(upload) = client.send(&Request::Begin).await? else {
        return Err(unexpected().into());
    };
    let mut chunk = vec![0; CHUNK as usize];
    let mut offset = 0;
    loop {
        let len = fill(&mut content, &mut chunk)
            .await
            .map_err(Error::Source)?;
        if len == 0 {
            break;
        }
        let request = Request::Append {
            upload,
            offset,
            bytes: chunk[..len].to_vec(),
        };
        let Response::Size(size) = client.send(&request).await? else {
            return Err(unexpected().into());
        };
        offset = size;
        if len < chunk.len() {
            break;
        }
    }
    let request = Request::Commit {
        upload,
        media_type: media_type.to_owned(),
    };
    match client.send(&request).await? {
        Response::Blob(blob) => Ok(blob),
        _ => Err(unexpected().into()),
    }
}

/// Adds each path of the export `export`, as `nix-store --export` writes it, that the store
/// lacks, in the export's order.
///
/// The export is read twice: once to find and hash each NAR, then once for each path added, its
/// NAR streamed from where it is in the export. Each path of the export is a temporary root of
/// the connection.
///
/// # Errors
///
/// The errors of [`export::read`], of every [`Daemon`] operation, and of a request of `blob`.
pub async fn import<R, W>(
    client: &impl Client,
    daemon: &mut Daemon<R, W>,
    export: &Blob,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let content = reader(client, export.hash, 0, export.size);
    let exported = export::read(futures::io::BufReader::new(content)).await?;
    let paths: Vec<String> = exported.iter().map(|path| path.info.path.clone()).collect();
    for path in &paths {
        daemon.add_temp_root(path).await?;
    }
    let valid = daemon.query_valid_paths(&paths).await?;
    for path in exported
        .iter()
        .filter(|path| !valid.contains(&path.info.path))
    {
        let nar = reader(client, export.hash, path.offset, path.info.nar_size);
        daemon.add_to_store_nar(&path.info, nar).await?;
    }
    Ok(())
}

/// Adds each path of the built closure `closure`, as [`CLOSURE`], that the store lacks, its NAR
/// streamed from `blob`, references first. Each path of the closure is a temporary root of the
/// connection.
///
/// # Errors
///
/// The errors of every [`Daemon`] operation, and of a request of `blob`, which also rejects a
/// closure that is not postcard of [`StorePath`]s.
pub async fn install<R, W>(
    client: &impl Client,
    daemon: &mut Daemon<R, W>,
    closure: &Blob,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let paths: Vec<StorePath> = locket::decode(&locket::blob::read(client, closure).await?)?;
    let names: Vec<String> = paths.iter().map(|path| path.path.clone()).collect();
    for name in &names {
        daemon.add_temp_root(name).await?;
    }
    let valid = daemon.query_valid_paths(&names).await?;
    for path in paths.iter().filter(|path| !valid.contains(&path.path)) {
        let nar = reader(client, path.nar.hash, 0, path.nar.size);
        daemon.add_to_store_nar(&PathInfo::from(path), nar).await?;
    }
    Ok(())
}

/// Adds the closure of `roots` to `blob`: the NAR of each path `blob` lacks, then the closure as
/// [`CLOSURE`]. Returns the closure's blob and its paths, references first.
///
/// Each NAR is read from the daemon and hashed, and read again to be added only where `blob`
/// lacks its hash.
///
/// # Errors
///
/// The errors of every [`Daemon`] operation, of [`closure::query`], and of a request of `blob`.
pub async fn add_closure<R, W>(
    client: &impl Client,
    daemon: &mut Daemon<R, W>,
    roots: impl IntoIterator<Item = impl Into<String>>,
) -> Result<(Blob, Vec<StorePath>)>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut paths = Vec::new();
    for info in closure::query(daemon, roots).await? {
        let nar = add_nar(client, daemon, &info).await?;
        paths.push(info.into_store_path(nar));
    }
    let closure = locket::blob::add(client, CLOSURE, &locket::encode(&paths)).await?;
    Ok((closure, paths))
}

/// Adds the regular file `name` at the top of the tree at `path` to `blob` as `media_type`, and
/// returns its blob; `None` where the tree holds no such file.
///
/// # Errors
///
/// The errors of every [`Daemon`] operation, of a [`Parser`], and of a request of `blob`.
pub async fn add_file<R, W>(
    client: &impl Client,
    daemon: &mut Daemon<R, W>,
    path: &str,
    name: &str,
    media_type: &str,
) -> Result<Option<Blob>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let info = daemon
        .query_path_info(path)
        .await?
        .ok_or_else(|| Error::Absent(path.to_owned()))?;
    let mut parser = Parser::new(daemon.nar_from_path(&info).await?);
    let mut added = None;
    while let Some((found, node)) = parser.next().await? {
        if found == name && matches!(node, Node::Regular { .. }) {
            added = Some(add(client, media_type, parser.contents()).await?);
        }
    }
    parser
        .into_inner()
        .read_to_end(&mut Vec::new())
        .await
        .map_err(Error::Source)?;
    Ok(added)
}

/// Adds the NAR of the path `info` describes to `blob` where `blob` lacks it, and returns its
/// blob.
async fn add_nar<R, W>(
    client: &impl Client,
    daemon: &mut Daemon<R, W>,
    info: &PathInfo,
) -> Result<Blob>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut nar = daemon.nar_from_path(info).await?;
    let mut hasher = blake3::Hasher::new();
    let mut chunk = vec![0; crate::wire::FRAME];
    loop {
        let len = nar.read(&mut chunk).await.map_err(Error::Source)?;
        if len == 0 {
            break;
        }
        hasher.update(&chunk[..len]);
    }
    let hash = Hash(*hasher.finalize().as_bytes());
    if let Response::Stat(Some(blob)) = client.send(&Request::Stat(hash)).await? {
        return Ok(blob);
    }
    add(client, NAR, daemon.nar_from_path(info).await?).await
}

/// Reads from `reader` until `buffer` is full or the reader ends, and returns how much it read.
async fn fill(reader: &mut (impl AsyncRead + Unpin), buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]).await? {
            0 => break,
            read => filled += read,
        }
    }
    Ok(filled)
}

/// Returns the error for a response that does not answer the request sent.
fn unexpected() -> locket::Error {
    locket::Error::Reject("unexpected response of `blob`".into())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use futures::executor::block_on;
    use locket::Interface;

    use super::*;

    /// A `blob` in memory: its uploads and its blobs, and the requests it was sent.
    #[derive(Default)]
    struct Blobs {
        uploads: RefCell<BTreeMap<u64, Vec<u8>>>,
        blobs: RefCell<BTreeMap<Hash, (Blob, Vec<u8>)>>,
        sent: RefCell<Vec<Request>>,
    }

    impl Client for Blobs {
        async fn send_bytes(
            &self,
            package: &str,
            interface: Interface,
            request: Vec<u8>,
        ) -> locket::Result<Vec<u8>> {
            assert_eq!((package, interface), ("locket:blob@1", Interface::Client));
            let request: Request = locket::decode(&request)?;
            self.sent.borrow_mut().push(request.clone());
            let response = match request {
                Request::Begin => {
                    let mut uploads = self.uploads.borrow_mut();
                    let upload = uploads.len() as u64;
                    uploads.insert(upload, Vec::new());
                    Response::Upload(upload)
                }
                Request::Append {
                    upload,
                    offset,
                    bytes,
                } => {
                    assert!(bytes.len() <= CHUNK as usize);
                    let mut uploads = self.uploads.borrow_mut();
                    let content = uploads.get_mut(&upload).expect("a begun upload");
                    content.truncate(offset as usize);
                    content.extend(bytes);
                    Response::Size(content.len() as u64)
                }
                Request::Commit { upload, media_type } => {
                    let content = self
                        .uploads
                        .borrow_mut()
                        .remove(&upload)
                        .expect("an upload");
                    let hash = Hash::of(&content);
                    let blob = Blob {
                        hash,
                        size: content.len() as u64,
                        media_type,
                    };
                    self.blobs
                        .borrow_mut()
                        .insert(hash, (blob.clone(), content));
                    Response::Blob(blob)
                }
                Request::Stat(hash) => {
                    Response::Stat(self.blobs.borrow().get(&hash).map(|(blob, _)| blob.clone()))
                }
                Request::Read { hash, offset, len } => {
                    assert!(len <= CHUNK);
                    let blobs = self.blobs.borrow();
                    let (_, content) = blobs.get(&hash).expect("a held blob");
                    let start = (offset as usize).min(content.len());
                    let end = (start + len as usize).min(content.len());
                    Response::Bytes(content[start..end].to_vec())
                }
            };
            Ok(locket::encode(&response))
        }
    }

    // Content longer than a chunk is added in chunks, and reads back whole from any offset.
    #[test]
    fn content_is_added_and_read_in_chunks() {
        let blobs = Blobs::default();
        let content: Vec<u8> = (0..(CHUNK as usize * 2 + 3)).map(|at| at as u8).collect();
        let blob = block_on(add(&blobs, NAR, &content[..])).expect("the blob");
        assert_eq!(blob.hash, Hash::of(&content));
        let appends = blobs
            .sent
            .borrow()
            .iter()
            .filter(|sent| matches!(sent, Request::Append { .. }))
            .count();
        assert_eq!(appends, 3);
        let mut read = Vec::new();
        let offset = u64::from(CHUNK) - 5;
        block_on(reader(&blobs, blob.hash, offset, 10).read_to_end(&mut read)).expect("a range");
        assert_eq!(read, content[offset as usize..offset as usize + 10]);
    }

    // A range of a blob `blob` does not hold fails to read with the request's error.
    #[test]
    fn failed_request_fails_the_reader() {
        struct Refusing;
        impl Client for Refusing {
            async fn send_bytes(
                &self,
                _: &str,
                _: Interface,
                _: Vec<u8>,
            ) -> locket::Result<Vec<u8>> {
                Err(locket::Error::Retry("blob restarting".into()))
            }
        }
        let failed = block_on(reader(&Refusing, Hash([0; 32]), 0, 1).read_to_end(&mut Vec::new()))
            .expect_err("a failed read");
        assert!(Error::Source(failed).is_transient());
    }
}
