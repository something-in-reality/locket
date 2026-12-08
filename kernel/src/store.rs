//! [`Store`]: the host's blob store, iroh-blobs' own, served pull only on iroh-blobs' protocol
//! ([`ALPN`]) and pulling what it lacks from other hosts.
//!
//! A blob is kept while a tag holds it:
//!
//! - one tag per component of the kernel's release, `release/<name>`, set at start;
//! - one per blob added or read, `held/<until>/<hash>`, which the collector's sweep removes once
//!   `until`, a time in seconds since the Unix epoch, has passed: [`HELD`] after the addition or
//!   the read.
//!
//! Before each sweep the store asks for the hashes to protect beside the tags ([`Protect`]): on a
//! store host, those `log` names. iroh-blobs' collector deletes every blob nothing protects.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use identity::EndpointId;
use iroh::endpoint::VarInt;
use iroh_blobs::api::TempTag;
use iroh_blobs::api::proto::BlobStatus;
use iroh_blobs::protocol::{ChunkRanges, ChunkRangesExt as _, ChunkRangesSeq, GetRequest};
use iroh_blobs::provider::events::EventSender;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use iroh_blobs::store::mem::MemStore;
use iroh_blobs::store::{GcConfig, ProtectCb, ProtectOutcome};
use iroh_blobs::util::{
    AsyncReadRecvStream, AsyncReadRecvStreamExtra, AsyncWriteSendStream,
    AsyncWriteSendStreamExtra,
};
use iroh_blobs::{Hash, HashAndFormat};
use locket::{Blob, Error, Result};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};

use crate::wire::Stream;
use crate::{Clock, Wire};

/// iroh-blobs' own protocol, on which a store is served.
pub(crate) const ALPN: &[u8] = iroh_blobs::ALPN;

/// How long a blob added or read is held: a day.
pub(crate) const HELD: Duration = Duration::from_hours(24);

/// How often the collector sweeps.
const COLLECT: Duration = Duration::from_hours(1);

/// The prefix of a tag that holds a blob added or read until a time.
const HELD_TAGS: &str = "held/";

/// The prefix of a tag that holds a component of the kernel's release.
const RELEASE_TAGS: &str = "release/";

/// The file of a component in a release directory, under the component's name.
const RELEASE_FILE: &str = "component.wasm";

/// A question the collector asks before each sweep: the hashes to protect beside the tags, or
/// `None` to skip the sweep.
pub(crate) type Protect = oneshot::Sender<Option<HashSet<Hash>>>;

/// A host's blob store.
#[derive(Clone)]
pub(crate) struct Store {
    blobs: iroh_blobs::api::Store,
    /// The directory of an on-disk store, whose disk bounds what a fetch writes; `None` in
    /// memory.
    dir: Option<PathBuf>,
    wire: Arc<dyn Wire>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens or creates the store in `dir`, which pulls through `wire` and asks each question
    /// of its collector on `protect`.
    ///
    /// # Errors
    ///
    /// Returns iroh-blobs' error where the store does not open.
    pub(crate) async fn open(
        dir: &Path,
        wire: Arc<dyn Wire>,
        clock: Arc<dyn Clock>,
        protect: mpsc::Sender<Protect>,
    ) -> io::Result<Store> {
        let mut options = Options::new(dir);
        options.gc = Some(collector(protect));
        let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options)
            .await
            .map_err(io::Error::other)?;
        Ok(Store {
            blobs: (*blobs).clone(),
            dir: Some(dir.to_owned()),
            wire,
            clock,
        })
    }

    /// Returns a store in memory, which pulls through `wire` and asks each question of its
    /// collector on `protect`.
    pub(crate) fn memory(
        wire: Arc<dyn Wire>,
        clock: Arc<dyn Clock>,
        protect: mpsc::Sender<Protect>,
    ) -> Store {
        let options = iroh_blobs::store::mem::Options {
            gc_config: Some(collector(protect)),
        };
        let blobs = MemStore::new_with_opts(options);
        Store {
            blobs: (*blobs).clone(),
            dir: None,
            wire,
            clock,
        }
    }

    /// Adds each component of the release in `dir`, `<name>/component.wasm`, and holds it by
    /// the tag `release/<name>` in place of the tags of an earlier release.
    ///
    /// # Errors
    ///
    /// Returns the error of a file that does not read, or of the store.
    pub(crate) async fn release(&self, dir: &Path) -> io::Result<()> {
        self.blobs
            .tags()
            .delete_prefix(RELEASE_TAGS)
            .await
            .map_err(io::Error::other)?;
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = std::path::absolute(entry.path().join(RELEASE_FILE))?;
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name();
            let tag = format!("{RELEASE_TAGS}{}", name.to_string_lossy());
            self.blobs
                .add_path(path)
                .with_named_tag(tag)
                .await
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    /// Adds the bytes of `content` and returns the blob of `media_type`, held for [`HELD`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the store fails or `content` fails to read.
    pub(crate) async fn add(
        &self,
        content: impl futures::Stream<Item = io::Result<Bytes>> + Send + 'static,
        media_type: String,
    ) -> Result<Blob> {
        let added = self.blobs.add_stream(content).await.temp_tag().await;
        let added = added.map_err(|error| failed("adding failed", error))?;
        let hash = added.hash();
        self.hold_for(hash).await?;
        let size = self.size(hash).await?.ok_or_else(|| {
            Error::Retry(format!("blob {} is not held whole", hash.to_hex()))
        })?;
        Ok(Blob {
            hash: locket::Hash(*hash.as_bytes()),
            size,
            media_type,
        })
    }

    /// Returns a reader of the blob `hash`, pulled first from `providers` in order where the
    /// store lacks it, and held for [`HELD`].
    ///
    /// # Errors
    ///
    /// As [`Store::fetch`].
    pub(crate) async fn read(
        &self,
        hash: locket::Hash,
        providers: &[EndpointId],
    ) -> Result<impl AsyncRead + Send + Unpin + use<>> {
        let hash = Hash::from_bytes(hash.0);
        self.fetch(hash, providers).await?;
        Ok(self.blobs.reader(hash))
    }

    /// Returns the bytes of the blob `hash`, as [`Store::read`] reads them.
    ///
    /// # Errors
    ///
    /// As [`Store::fetch`], and [`Error::Retry`] where the store fails to read it.
    pub(crate) async fn bytes(&self, hash: locket::Hash, providers: &[EndpointId]) -> Result<Bytes> {
        let hash = Hash::from_bytes(hash.0);
        self.fetch(hash, providers).await?;
        let bytes = self.blobs.get_bytes(hash).await;
        bytes.map_err(|error| failed("reading failed", error))
    }

    /// Makes the store hold the blob `hash`, pulled from `provider` where it lacks it, for
    /// [`HELD`].
    ///
    /// # Errors
    ///
    /// As [`Store::fetch`].
    pub(crate) async fn hold(&self, hash: locket::Hash, provider: EndpointId) -> Result<()> {
        self.fetch(Hash::from_bytes(hash.0), &[provider]).await
    }

    /// Brings the blob `hash` into the store, pulled from `providers` in order where it lacks
    /// it, and holds it for [`HELD`].
    ///
    /// A pull first takes the blob's verified size, and writes nothing unless the disk has
    /// room for the rest of it whole. A pull resumes from what the store holds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where no provider but this host is named, the disk lacks room,
    /// or no provider serves the blob.
    pub(crate) async fn fetch(&self, hash: Hash, providers: &[EndpointId]) -> Result<()> {
        let _held = self.temporary(hash).await?;
        let own = self.wire.id();
        let mut reasons = Vec::new();
        for &provider in providers.iter().filter(|provider| **provider != own) {
            if self.complete(hash).await? {
                break;
            }
            match self.pull(hash, provider).await {
                Ok(()) => break,
                Err(error) => reasons.push(format!("{provider}: {error}")),
            }
        }
        if !self.complete(hash).await? {
            let reasons = if reasons.is_empty() {
                "no provider".to_owned()
            } else {
                reasons.join("; ")
            };
            return Err(Error::Retry(format!(
                "blob {} is not held: {reasons}",
                hash.to_hex()
            )));
        }
        self.hold_for(hash).await
    }

    /// Pulls what the store lacks of the blob `hash` from `provider`, once its verified size
    /// fits on the disk.
    async fn pull(&self, hash: Hash, provider: EndpointId) -> Result<()> {
        let sizes = GetRequest::new(hash, ChunkRangesSeq::from_ranges([ChunkRanges::last_chunk()]));
        let stream = self.wire.open(provider, ALPN).await?;
        let got = self.blobs.remote().execute_get(pair(stream), sizes).complete();
        got.await.map_err(|error| failed("its size was not served", error))?;
        let size = self.blobs.observe(hash).await;
        let size = size.map_err(|error| failed("its size was not held", error))?.size();
        let local = self.blobs.remote().local(hash).await;
        let local = local.map_err(|error| failed("the store failed", error))?;
        fits(size.saturating_sub(local.local_bytes()), self.available()?)?;
        let stream = self.wire.open(provider, ALPN).await?;
        let got = self.blobs.remote().fetch(pair(stream), hash).complete();
        got.await.map_err(|error| failed("it was not served", error))?;
        Ok(())
    }

    /// Serves the store's blobs on `stream`, one request of iroh-blobs' protocol, refusing a
    /// push.
    pub(crate) async fn serve(&self, stream: Stream) {
        let (reader, writer) = halves(stream);
        let pair = iroh_blobs::provider::StreamPair::new(0, reader, writer, EventSender::DEFAULT);
        if let Err(error) = iroh_blobs::provider::handle_stream(pair, self.blobs.clone()).await {
            tracing::debug!("serving a blob failed: {error:#}");
        }
    }

    /// Returns each blob the store holds whole.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the store fails.
    pub(crate) async fn hashes(&self) -> Result<Vec<locket::Hash>> {
        let hashes = self.blobs.list().hashes().await;
        let hashes = hashes.map_err(|error| failed("listing failed", error))?;
        Ok(hashes.into_iter().map(|hash| locket::Hash(*hash.as_bytes())).collect())
    }

    /// Removes the tags of blobs added or read whose time has passed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the store fails.
    pub(crate) async fn expire(&self) -> Result<()> {
        let now = format!("{HELD_TAGS}{:020}", self.clock.now().as_secs());
        let expired = self.blobs.tags().delete_range(HELD_TAGS.to_owned()..now).await;
        expired.map_err(|error| failed("expiring failed", error))?;
        Ok(())
    }

    /// Flushes the store to its disk and closes it.
    pub(crate) async fn shutdown(&self) {
        if let Err(error) = self.blobs.shutdown().await {
            tracing::debug!("closing the store failed: {error}");
        }
    }

    /// Holds the blob `hash` for [`HELD`] from now.
    async fn hold_for(&self, hash: Hash) -> Result<()> {
        let until = (self.clock.now() + HELD).as_secs();
        let tag = format!("{HELD_TAGS}{until:020}/{}", hash.to_hex());
        let set = self.blobs.tags().set(tag, HashAndFormat::raw(hash)).await;
        set.map_err(|error| failed("holding failed", error))
    }

    /// Returns a temporary tag of the blob `hash`, which holds it while a pull runs.
    async fn temporary(&self, hash: Hash) -> Result<TempTag> {
        let tag = self.blobs.tags().temp_tag(HashAndFormat::raw(hash)).await;
        tag.map_err(|error| failed("holding failed", error))
    }

    /// Returns whether the store holds the blob `hash` whole.
    async fn complete(&self, hash: Hash) -> Result<bool> {
        Ok(self.size(hash).await?.is_some())
    }

    /// Returns the size of the blob `hash` where the store holds it whole.
    async fn size(&self, hash: Hash) -> Result<Option<u64>> {
        let status = self.blobs.status(hash).await;
        match status.map_err(|error| failed("the store failed", error))? {
            BlobStatus::Complete { size } => Ok(Some(size)),
            BlobStatus::Partial { .. } | BlobStatus::NotFound => Ok(None),
        }
    }

    /// Returns the bytes available to this process on the store's disk, `u64::MAX` in memory.
    fn available(&self) -> Result<u64> {
        let Some(dir) = &self.dir else {
            return Ok(u64::MAX);
        };
        let disk = rustix::fs::statvfs(dir);
        let disk = disk.map_err(|error| failed("the disk's free space does not read", error))?;
        Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
    }
}

/// Refuses a pull of `needed` bytes unless the disk's `available` bytes hold them.
///
/// # Errors
///
/// Returns [`Error::Retry`] where they do not.
fn fits(needed: u64, available: u64) -> Result<()> {
    if needed > available {
        return Err(Error::Retry(format!(
            "the disk lacks room: {needed} bytes needed, {available} available"
        )));
    }
    Ok(())
}

/// Returns the error of a store operation that failed with `error`.
fn failed(what: &str, error: impl std::fmt::Display) -> Error {
    Error::Retry(format!("{what}: {error}"))
}

/// Returns the collector's configuration: a sweep each [`COLLECT`], after a question on
/// `protect` whose answer adds the hashes to protect, or skips the sweep.
fn collector(protect: mpsc::Sender<Protect>) -> GcConfig {
    let add_protected: ProtectCb = Arc::new(move |live: &mut HashSet<Hash>| {
        let protect = protect.clone();
        Box::pin(async move {
            let (answer, answered) = oneshot::channel();
            if protect.send(answer).await.is_err() {
                return ProtectOutcome::Abort;
            }
            match answered.await {
                Ok(Some(hashes)) => {
                    live.extend(hashes);
                    ProtectOutcome::Continue
                }
                Ok(None) | Err(_) => ProtectOutcome::Abort,
            }
        })
    });
    GcConfig {
        interval: COLLECT,
        add_protected: Some(add_protected),
    }
}

/// The reading half of a stream, as iroh-blobs reads one.
struct Reader(Pin<Box<dyn AsyncRead + Send + Sync>>);

impl AsyncReadRecvStreamExtra for Reader {
    fn inner(&mut self) -> &mut (impl AsyncRead + Unpin + Send) {
        &mut self.0
    }

    fn stop(&mut self, _: VarInt) -> io::Result<()> {
        Ok(())
    }

    fn id(&self) -> u64 {
        0
    }
}

/// The writing half of a stream, as iroh-blobs writes one. Dropping it ends the peer's reading.
struct Writer(Pin<Box<dyn AsyncWrite + Send + Sync>>);

impl AsyncWriteSendStreamExtra for Writer {
    fn inner(&mut self) -> &mut (impl AsyncWrite + Unpin + Send) {
        &mut self.0
    }

    fn reset(&mut self, _: VarInt) -> io::Result<()> {
        Ok(())
    }

    async fn stopped(&mut self) -> io::Result<Option<VarInt>> {
        std::future::pending().await
    }

    fn id(&self) -> u64 {
        0
    }
}

/// Returns the halves of `stream` as iroh-blobs reads and writes them.
fn halves(stream: Stream) -> (AsyncReadRecvStream<Reader>, AsyncWriteSendStream<Writer>) {
    (
        AsyncReadRecvStream::new(Reader(stream.recv)),
        AsyncWriteSendStream::new(Writer(stream.send)),
    )
}

/// Returns `stream` as the stream pair of one get request.
fn pair(
    stream: Stream,
) -> iroh_blobs::get::StreamPair<AsyncReadRecvStream<Reader>, AsyncWriteSendStream<Writer>> {
    let (reader, writer) = halves(stream);
    iroh_blobs::get::StreamPair::new(0, reader, writer)
}

/// The bytes of `reader`, as a stream of chunks.
pub(crate) fn chunks(
    reader: impl AsyncRead + Send + 'static,
) -> impl futures::Stream<Item = io::Result<Bytes>> + Send + 'static {
    tokio_util::io::ReaderStream::new(reader)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A pull is refused where the disk lacks room for the rest of the blob, and allowed where
    // it has exactly that room.
    #[test]
    fn a_pull_fits_the_disk_or_is_refused() {
        assert!(fits(10, 10).is_ok());
        assert!(fits(0, 0).is_ok());
        assert!(matches!(fits(11, 10), Err(Error::Retry(_))));
    }

    // A held tag's name orders by its time, so the tags whose time has passed are one range.
    #[test]
    fn held_tags_order_by_their_time() {
        let tag = |until: u64| format!("{HELD_TAGS}{until:020}/{}", "ab".repeat(32));
        let now = format!("{HELD_TAGS}{:020}", 1_000);
        assert!(tag(999) < now);
        assert!(tag(1_000) > now);
        assert!(tag(99_999_999_999) > now);
    }
}
