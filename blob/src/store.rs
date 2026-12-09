//! [`Store`]: the host's blob store, iroh-blobs' own, served pull only on iroh-blobs' protocol
//! and pulling what it lacks from other hosts through the kernel.
//!
//! A blob is kept while a tag holds it:
//!
//! - one tag per component of the kernel's release, `release/<name>`, set as the store opens;
//! - one per blob written or read, `held/<until>/<hash>`, which is removed before a sweep once
//!   `until`, a time in seconds since the Unix epoch, has passed: [`HELD`] after the write or the
//!   read.
//!
//! Before each sweep the collector asks for the hashes to protect beside the tags, or whether to
//! skip the sweep ([`Protect`]). iroh-blobs' collector deletes every blob nothing protects.

use std::collections::HashSet;
use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::Stream;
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
    AsyncReadRecvStream, AsyncReadRecvStreamExtra, AsyncWriteSendStream, AsyncWriteSendStreamExtra,
};
use iroh_blobs::{Hash, HashAndFormat};
use schema::Principal;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncSeekExt as _, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{Clock, Error, Network, Stream as Wired};

/// How long a blob written or read is held: a day.
const HELD: Duration = Duration::from_hours(24);

/// How often the collector sweeps on a host.
pub const COLLECT: Duration = Duration::from_hours(1);

/// The prefix of a tag that holds a blob read until a time.
const HELD_TAGS: &str = "held/";

/// The prefix of a tag that holds a component of the kernel's release.
const RELEASE_TAGS: &str = "release/";

/// The file of a component in a release directory, under the component's name.
const RELEASE_FILE: &str = "component.wasm";

/// A question the collector asks before each sweep: the hashes to protect beside the tags, or
/// `None` to skip the sweep.
pub(crate) type Protect = oneshot::Sender<Option<HashSet<schema::Hash>>>;

/// Where a store keeps its blobs, and what bounds a pull.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Room {
    /// On disk in the directory, bounded by its disk's free space.
    Disk(PathBuf),
    /// In memory, bounded by the bytes stated free.
    Memory(u64),
}

/// A host's blob store: iroh-blobs' own, which pulls what it lacks from the stores of other
/// kernels through `network`.
#[derive(Clone)]
pub(crate) struct Store {
    blobs: iroh_blobs::api::Store,
    room: Room,
    /// `blob`'s own principal, whose kernel is this one.
    own: Principal,
    network: Arc<dyn Network>,
    clock: Arc<dyn Clock>,
    /// The collector's runs begun.
    #[cfg(feature = "test-utils")]
    runs: Arc<watch::Sender<u64>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("room", &self.room)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens or creates the store in `room` of the kernel `own` is of, which pulls through
    /// `network`, holds by `clock`'s time, and sweeps each `every`; returns it, and the questions
    /// its collector asks.
    ///
    /// # Errors
    ///
    /// Returns iroh-blobs' error where the store on disk does not open.
    pub(crate) async fn open(
        room: Room,
        own: Principal,
        network: Arc<dyn Network>,
        clock: Arc<dyn Clock>,
        every: Duration,
    ) -> io::Result<(Store, mpsc::Receiver<Protect>)> {
        let (protect, asked) = mpsc::channel(1);
        let runs = Arc::new(watch::Sender::new(0));
        #[cfg(feature = "test-utils")]
        let counted = Arc::clone(&runs);
        let gc = collector(protect, runs, every);
        let blobs = match &room {
            Room::Disk(dir) => {
                let mut options = Options::new(dir);
                options.gc = Some(gc);
                let blobs = FsStore::load_with_opts(dir.join("blobs.db"), options).await;
                (*blobs.map_err(io::Error::other)?).clone()
            }
            Room::Memory(_) => {
                let options = iroh_blobs::store::mem::Options {
                    gc_config: Some(gc),
                };
                (*MemStore::new_with_opts(options)).clone()
            }
        };
        let store = Store {
            blobs,
            room,
            own,
            network,
            clock,
            #[cfg(feature = "test-utils")]
            runs: counted,
        };
        Ok((store, asked))
    }

    /// Waits until a sweep the collector begins after this call has ended, or been skipped.
    #[cfg(feature = "test-utils")]
    pub(crate) async fn swept(&self) {
        let mut runs = self.runs.subscribe();
        let begun = *runs.borrow_and_update();
        drop(runs.wait_for(|runs| *runs >= begun + 2).await);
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

    /// Returns the bytes of the blob `hash`, pulled first from `providers` in order where the
    /// store lacks it, and held for [`HELD`].
    ///
    /// # Errors
    ///
    /// As [`Store::fetch`], and [`Error::Store`] where the store fails to read it.
    pub(crate) async fn bytes(
        &self,
        hash: schema::Hash,
        providers: &[Principal],
    ) -> Result<Bytes, Error> {
        self.fetch(hash, providers).await?;
        let bytes = self.blobs.get_bytes(iroh(hash)).await;
        bytes.map_err(|error| Error::Store(error.into()))
    }

    /// Returns a reader of the `length` bytes of the blob `hash` from `start`, pulled first from
    /// `providers` in order where the store lacks it, and held for [`HELD`].
    ///
    /// # Errors
    ///
    /// As [`Store::fetch`], and [`Error::Store`] where the store fails to seek.
    pub(crate) async fn reader(
        &self,
        hash: schema::Hash,
        providers: &[Principal],
        (start, length): (u64, u64),
    ) -> Result<impl AsyncRead + Send + 'static + use<>, Error> {
        self.fetch(hash, providers).await?;
        let mut reader = self.blobs.reader(iroh(hash));
        let seeked = reader.seek(SeekFrom::Start(start)).await;
        seeked.map_err(|error| Error::Store(error.into()))?;
        Ok(reader.take(length))
    }

    /// Adds `content` to the store as it arrives and holds it for [`HELD`]; returns its hash and
    /// size. Where `incomplete` receives why the content is incomplete first, the add is dropped,
    /// which aborts the store's import.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Incomplete`] with what `incomplete` receives, and [`Error::Store`] where
    /// the store fails.
    pub(crate) async fn add(
        &self,
        content: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
        incomplete: oneshot::Receiver<String>,
    ) -> Result<schema::blob::Object, Error> {
        let add = async { self.blobs.add_stream(content).await.temp_tag().await };
        let added = tokio::select! {
            added = add => added.map_err(|error| Error::Store(error.into()))?,
            Ok(reason) = incomplete => return Err(Error::Incomplete(reason)),
        };
        let hash = added.hash();
        let size = self.size(hash).await?.ok_or(Error::Partial)?;
        self.hold_for(hash).await?;
        Ok(schema::blob::Object {
            hash: schema::Hash(*hash.as_bytes()),
            size,
        })
    }

    /// Brings the blob `hash` into the store, pulled from the hosts of `providers` in order where
    /// it lacks it, and holds it for a day.
    ///
    /// A pull first takes the blob's verified size, and writes nothing unless the disk has room
    /// for the rest of it whole. A pull resumes from what the store holds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unheld`] where no provider but this host is named, the disk lacks room,
    /// or no provider serves the blob, and [`Error::Store`] where the store fails.
    pub(crate) async fn fetch(
        &self,
        hash: schema::Hash,
        providers: &[Principal],
    ) -> Result<(), Error> {
        let hash = iroh(hash);
        let _held = self.temporary(hash).await?;
        let mut reasons = Vec::new();
        let others = providers
            .iter()
            .filter(|provider| !self.own.vouches(provider));
        for provider in others {
            if self.complete(hash).await? {
                break;
            }
            match self.pull(hash, provider).await {
                Ok(()) => break,
                Err(error) => reasons.push(format!("{provider}: {}", schema::Report::new(&error))),
            }
        }
        if !self.complete(hash).await? {
            return Err(Error::Unheld {
                hash: schema::Hash(*hash.as_bytes()),
                reasons: if reasons.is_empty() {
                    "no provider".to_owned()
                } else {
                    reasons.join("; ")
                },
            });
        }
        self.hold_for(hash).await
    }

    /// Pulls what the store lacks of the blob `hash` from `provider`, once its verified size
    /// fits on the disk.
    async fn pull(&self, hash: Hash, provider: &Principal) -> Result<(), Error> {
        let sizes = GetRequest::new(
            hash,
            ChunkRangesSeq::from_ranges([ChunkRanges::last_chunk()]),
        );
        let stream = self.network.open(provider).await.map_err(Error::Network)?;
        let got = self
            .blobs
            .remote()
            .execute_get(pair(stream), sizes)
            .complete();
        got.await.map_err(|error| Error::Pull(error.into()))?;
        let size = self.blobs.observe(hash).await;
        let size = size.map_err(|error| Error::Store(error.into()))?.size();
        let local = self.blobs.remote().local(hash).await;
        let local = local.map_err(|error| Error::Store(error.into()))?;
        fits(size.saturating_sub(local.local_bytes()), self.available()?)?;
        let stream = self.network.open(provider).await.map_err(Error::Network)?;
        let got = self.blobs.remote().fetch(pair(stream), hash).complete();
        got.await.map_err(|error| Error::Pull(error.into()))?;
        Ok(())
    }

    /// Serves the store's blobs on `stream`, one request of iroh-blobs' protocol, refusing a
    /// push.
    pub(crate) async fn serve(&self, stream: Wired) {
        let (reader, writer) = halves(stream);
        let pair = iroh_blobs::provider::StreamPair::new(0, reader, writer, EventSender::DEFAULT);
        if let Err(error) = iroh_blobs::provider::handle_stream(pair, self.blobs.clone()).await {
            tracing::debug!("serving a blob failed: {error:#}");
        }
    }

    /// Removes the tags of blobs written or read whose time has passed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the store fails.
    pub(crate) async fn expire(&self) -> Result<(), Error> {
        let now = format!("{HELD_TAGS}{:020}", self.clock.now().as_secs());
        let expired = self
            .blobs
            .tags()
            .delete_range(HELD_TAGS.to_owned()..now)
            .await;
        expired.map_err(|error| Error::Store(error.into()))?;
        Ok(())
    }

    /// Returns whether the store holds the blob `hash` whole.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the store fails.
    pub(crate) async fn holds(&self, hash: schema::Hash) -> Result<bool, Error> {
        self.complete(iroh(hash)).await
    }

    /// Adds `bytes`, held for [`HELD`] as a write is, and returns its hash.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] where the store fails.
    #[cfg(feature = "test-utils")]
    pub(crate) async fn add_bytes(&self, bytes: Vec<u8>) -> Result<schema::Hash, Error> {
        let added = self.blobs.add_bytes(bytes).temp_tag().await;
        let added = added.map_err(|error| Error::Store(error.into()))?;
        self.hold_for(added.hash()).await?;
        Ok(schema::Hash(*added.hash().as_bytes()))
    }

    /// Holds the blob `hash` for [`HELD`] from now.
    async fn hold_for(&self, hash: Hash) -> Result<(), Error> {
        let until = (self.clock.now() + HELD).as_secs();
        let tag = format!("{HELD_TAGS}{until:020}/{}", hash.to_hex());
        let set = self.blobs.tags().set(tag, HashAndFormat::raw(hash)).await;
        set.map_err(|error| Error::Store(error.into()))
    }

    /// Returns a temporary tag of the blob `hash`, which holds it while a pull runs.
    async fn temporary(&self, hash: Hash) -> Result<TempTag, Error> {
        let tag = self.blobs.tags().temp_tag(HashAndFormat::raw(hash)).await;
        tag.map_err(|error| Error::Store(error.into()))
    }

    /// Returns whether the store holds the blob `hash` whole.
    async fn complete(&self, hash: Hash) -> Result<bool, Error> {
        Ok(self.size(hash).await?.is_some())
    }

    /// Returns the size of the blob `hash` where the store holds it whole.
    async fn size(&self, hash: Hash) -> Result<Option<u64>, Error> {
        let status = self.blobs.status(hash).await;
        match status.map_err(|error| Error::Store(error.into()))? {
            BlobStatus::Complete { size } => Ok(Some(size)),
            BlobStatus::Partial { .. } | BlobStatus::NotFound => Ok(None),
        }
    }

    /// Returns the bytes available to this process on the store's disk, or those stated free in
    /// memory.
    fn available(&self) -> Result<u64, Error> {
        let dir = match &self.room {
            Room::Disk(dir) => dir,
            Room::Memory(free) => return Ok(*free),
        };
        let disk = rustix::fs::statvfs(dir).map_err(|error| Error::Store(error.into()))?;
        Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
    }
}

/// Returns iroh-blobs' hash of `hash`.
fn iroh(hash: schema::Hash) -> Hash {
    Hash::from_bytes(hash.0)
}

/// Refuses a pull of `needed` bytes unless the disk's `available` bytes hold them.
///
/// # Errors
///
/// Returns [`Error::Room`] where they do not.
fn fits(needed: u64, available: u64) -> Result<(), Error> {
    if needed > available {
        return Err(Error::Room { needed, available });
    }
    Ok(())
}

/// Returns the collector's configuration: a sweep each `every`, after a question on `protect`
/// whose answer adds the hashes to protect, or skips the sweep. Each question counts a run on
/// `runs`.
fn collector(
    protect: mpsc::Sender<Protect>,
    runs: Arc<watch::Sender<u64>>,
    every: Duration,
) -> GcConfig {
    let add_protected: ProtectCb = Arc::new(move |live: &mut HashSet<Hash>| {
        let protect = protect.clone();
        runs.send_modify(|runs| *runs += 1);
        Box::pin(async move {
            let (answer, answered) = oneshot::channel();
            if protect.send(answer).await.is_err() {
                return ProtectOutcome::Abort;
            }
            match answered.await {
                Ok(Some(hashes)) => {
                    live.extend(hashes.into_iter().map(iroh));
                    ProtectOutcome::Continue
                }
                Ok(None) | Err(_) => ProtectOutcome::Abort,
            }
        })
    });
    GcConfig {
        interval: every,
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
fn halves(stream: Wired) -> (AsyncReadRecvStream<Reader>, AsyncWriteSendStream<Writer>) {
    (
        AsyncReadRecvStream::new(Reader(stream.recv)),
        AsyncWriteSendStream::new(Writer(stream.send)),
    )
}

/// Returns `stream` as the stream pair of one get request.
fn pair(
    stream: Wired,
) -> iroh_blobs::get::StreamPair<AsyncReadRecvStream<Reader>, AsyncWriteSendStream<Writer>> {
    let (reader, writer) = halves(stream);
    iroh_blobs::get::StreamPair::new(0, reader, writer)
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
        assert!(matches!(fits(11, 10), Err(Error::Room { .. })));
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
