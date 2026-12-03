//! The collector's protected set, and [`Cache`]: the disk of a store with a bucket, a cache of
//! the bucket.
//!
//! iroh-blobs deletes a blob only by its collector, which marks every tag and temporary tag, a
//! hash sequence's with every blob it lists, then asks [`protect`] for more, then sweeps the
//! rest. A store's tags hold the consumers' records alone ([`crate::kept`]), so [`protect`]
//! returns what the records reach. A store with a bucket leaves out of it, while free space is
//! under [`Bucket::min_free`](crate::Bucket), the blobs the bucket holds that it evicts, least
//! recently read first.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use futures_util::StreamExt as _;
use iroh_blobs::Hash;
use iroh_blobs::api::blobs::BlobStatus;
use iroh_blobs::store::{ProtectCb, ProtectOutcome};
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::error::{Error, Result};
use crate::kept;

/// The disk a store writes on, whose free space bounds what it writes.
#[derive(Debug, Clone)]
pub(crate) enum Disk {
    /// The filesystem of the directory: what statvfs counts available to this process.
    Fs(PathBuf),
    /// A disk of `size` bytes of which the directory's files are the only use.
    #[cfg(test)]
    Sized { dir: PathBuf, size: Arc<AtomicU64> },
}

impl Disk {
    /// Returns the bytes free.
    ///
    /// # Errors
    ///
    /// [`Error::Disk`] if the free space cannot be read.
    pub(crate) fn available(&self) -> Result<u64> {
        match self {
            Disk::Fs(dir) => available(dir),
            #[cfg(test)]
            Disk::Sized { dir, size } => {
                let used = used(dir).map_err(|source| Error::Disk {
                    path: dir.clone(),
                    source,
                })?;
                Ok(size.load(Ordering::SeqCst).saturating_sub(used))
            }
        }
    }
}

/// Returns the bytes available to this process on the filesystem of `dir`.
pub(crate) fn available(dir: &Path) -> Result<u64> {
    let disk = rustix::fs::statvfs(dir).map_err(|source| Error::Disk {
        path: dir.to_owned(),
        source: source.into(),
    })?;
    Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
}

/// Returns the bytes of every file under `dir`.
#[cfg(test)]
pub(crate) fn used(dir: &Path) -> std::io::Result<u64> {
    let mut used = 0;
    for entry in std::fs::read_dir(dir)? {
        // An entry removed while it is listed holds nothing.
        let Ok(kind) = entry.and_then(|entry| Ok((entry.file_type()?, entry))) else {
            continue;
        };
        let (kind, entry) = kind;
        used += if kind.is_dir() {
            used_or_gone(&entry.path())?
        } else {
            entry.metadata().map_or(0, |metadata| metadata.len())
        };
    }
    Ok(used)
}

/// Returns the bytes of every file under `dir`, none when it is gone.
#[cfg(test)]
fn used_or_gone(dir: &Path) -> std::io::Result<u64> {
    match used(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        used => used,
    }
}

/// The disk of a store with a bucket: what it keeps free, what is being written, what is
/// waited for, and when each blob was last read.
#[derive(Debug, Clone)]
pub(crate) struct Cache {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    disk: Disk,
    min_free: u64,
    /// The bytes granted by [`Cache::room`] and not yet written.
    reserved: AtomicU64,
    /// The bytes [`Cache::room`] waits for.
    wanted: AtomicU64,
    /// The uploads under way, whose blobs the collector may evict once they end.
    uploading: AtomicUsize,
    /// Each blob's last read, by a count of reads.
    reads: Mutex<BTreeMap<Hash, u64>>,
    /// The count of reads.
    read: AtomicU64,
    /// Each pass of the collector: the bytes of the blobs it could evict, when free space was
    /// under the floor.
    passes: watch::Sender<Pass>,
}

/// A pass of the collector over a store with a bucket.
#[derive(Debug, Clone, Copy, Default)]
struct Pass {
    /// The passes before it.
    number: u64,
    /// The bytes of the blobs the bucket holds and no reader holds, all of which the pass could
    /// evict, when free space was under the floor.
    evictable: Option<u64>,
}

/// Room granted on the disk: its bytes count as written until it drops.
#[derive(Debug)]
pub(crate) struct Room {
    cache: Cache,
    bytes: u64,
}

impl Drop for Room {
    fn drop(&mut self) {
        self.cache
            .inner
            .reserved
            .fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

/// Bytes [`Cache::room`] waits for, until it drops.
struct Wanted<'a> {
    cache: &'a Cache,
    bytes: u64,
}

impl Drop for Wanted<'_> {
    fn drop(&mut self) {
        self.cache
            .inner
            .wanted
            .fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

/// An upload under way, until it drops.
#[derive(Debug)]
pub(crate) struct Uploading {
    cache: Cache,
}

impl Drop for Uploading {
    fn drop(&mut self) {
        self.cache.inner.uploading.fetch_sub(1, Ordering::SeqCst);
        // An upload's end makes its blob evictable at the next pass.
        self.cache.inner.passes.send_modify(|_| {});
    }
}

impl Cache {
    /// Returns the cache on `disk`, keeping `min_free` bytes free.
    pub(crate) fn new(disk: Disk, min_free: u64) -> Cache {
        Cache {
            inner: Arc::new(Inner {
                disk,
                min_free,
                reserved: AtomicU64::new(0),
                wanted: AtomicU64::new(0),
                uploading: AtomicUsize::new(0),
                reads: Mutex::default(),
                read: AtomicU64::new(0),
                passes: watch::Sender::new(Pass::default()),
            }),
        }
    }

    /// Records a read of `hash`.
    pub(crate) fn read(&self, hash: Hash) {
        let read = self.inner.read.fetch_add(1, Ordering::SeqCst);
        self.reads().insert(hash, read);
    }

    /// Counts an upload under way until the returned value drops.
    pub(crate) fn uploading(&self) -> Uploading {
        self.inner.uploading.fetch_add(1, Ordering::SeqCst);
        Uploading {
            cache: self.clone(),
        }
    }

    /// Returns room for `needed` bytes of the blob `hash`, once free space less the room already
    /// granted holds them above [`Bucket::min_free`](crate::Bucket).
    ///
    /// The wait ends at the first pass of the collector after which there is room, or after
    /// which there cannot be: the room and every blob the pass could evict are fewer bytes than
    /// `needed`, and no upload is under way to make more evictable. An upload's end
    /// wakes it too.
    ///
    /// # Errors
    ///
    /// - [`Error::Full`] if the blob cannot fit.
    /// - [`Error::Disk`] if the free space cannot be read.
    pub(crate) async fn room(&self, hash: Hash, needed: u64) -> Result<Room> {
        let mut passes = self.inner.passes.subscribe();
        let mut wanted: Option<(Wanted<'_>, u64)> = None;
        loop {
            let pass = *passes.borrow_and_update();
            let room = self.room_free()?;
            if room >= needed {
                self.inner.reserved.fetch_add(needed, Ordering::SeqCst);
                return Ok(Room {
                    cache: self.clone(),
                    bytes: needed,
                });
            }
            let uploading = self.inner.uploading.load(Ordering::SeqCst) > 0;
            if let Some(evictable) = pass.evictable
                && wanted
                    .as_ref()
                    .is_some_and(|(_, since)| pass.number > *since)
                && !uploading
                && room.saturating_add(evictable) < needed
            {
                return Err(Error::Full {
                    content: iroh_blobs::HashAndFormat::raw(hash),
                    needed,
                    available: room,
                });
            }
            if wanted.is_none() {
                self.inner.wanted.fetch_add(needed, Ordering::SeqCst);
                let since = Wanted {
                    cache: self,
                    bytes: needed,
                };
                wanted = Some((since, pass.number));
                debug!(%hash, needed, room, "waiting for room");
            }
            passes
                .changed()
                .await
                .expect("the cache holds the sender of its passes");
        }
    }

    /// Returns the bytes free above the floor and the room granted.
    fn room_free(&self) -> Result<u64> {
        let floor = self.floor();
        Ok(self.inner.disk.available()?.saturating_sub(floor))
    }

    /// Returns the bytes kept free: [`Bucket::min_free`](crate::Bucket) and the room granted.
    fn floor(&self) -> u64 {
        self.inner
            .min_free
            .saturating_add(self.inner.reserved.load(Ordering::SeqCst))
    }

    /// Returns the blobs of `reached` to evict: none while free space is at or above the floor
    /// and the bytes waited for, and otherwise, least recently read first, blobs `uploaded` to
    /// the bucket and whole on the disk that no reader holds (`marked`), and no hash sequence of `roots`, until
    /// what the pass sweeps of the blobs nothing keeps and they would make free space the floor,
    /// the bytes waited for, and [`Bucket::min_free`] again.
    ///
    /// [`Bucket::min_free`]: crate::Bucket
    async fn evicted(
        &self,
        blobs: &iroh_blobs::api::Store,
        reached: &BTreeSet<Hash>,
        roots: &BTreeSet<Hash>,
        marked: &HashSet<Hash>,
        uploaded: &BTreeSet<Hash>,
    ) -> Result<BTreeSet<Hash>> {
        let wanted = self.inner.wanted.load(Ordering::SeqCst);
        let floor = self.floor().saturating_add(wanted);
        let available = self.inner.disk.available()?;
        if available >= floor {
            self.pass(None);
            return Ok(BTreeSet::new());
        }
        let (mut candidates, mut swept) = (Vec::new(), 0);
        let mut listed = blobs.blobs().list().stream().await?;
        while let Some(hash) = listed.next().await {
            let hash = hash?;
            if marked.contains(&hash) {
                continue;
            }
            let BlobStatus::Complete { size } = blobs.blobs().status(hash).await? else {
                continue;
            };
            if !reached.contains(&hash) {
                swept += size;
            } else if !roots.contains(&hash) && uploaded.contains(&hash) {
                candidates.push((hash, size));
            }
        }
        {
            let reads = self.reads();
            candidates.sort_by_key(|(hash, _)| (reads.get(hash).copied(), *hash));
        }
        let evictable = candidates.iter().map(|(_, size)| size).sum::<u64>() + swept;
        let target = floor
            .saturating_add(self.inner.min_free)
            .saturating_sub(available)
            .saturating_sub(swept);
        let mut freed = 0;
        let evicted: BTreeSet<Hash> = candidates
            .into_iter()
            .take_while(|(_, size)| {
                let take = freed < target;
                freed += size;
                take
            })
            .map(|(hash, _)| hash)
            .collect();
        {
            let mut reads = self.reads();
            for hash in &evicted {
                reads.remove(hash);
            }
        }
        debug!(
            available,
            floor,
            evictable,
            evicted = evicted.len(),
            "evicting blobs"
        );
        self.pass(Some(evictable));
        Ok(evicted)
    }

    /// Publishes a pass that could evict `evictable` bytes.
    fn pass(&self, evictable: Option<u64>) {
        self.inner.passes.send_modify(|pass| {
            *pass = Pass {
                number: pass.number + 1,
                evictable,
            };
        });
    }

    /// Returns each blob's last read.
    fn reads(&self) -> std::sync::MutexGuard<'_, BTreeMap<Hash, u64>> {
        self.inner
            .reads
            .lock()
            .expect("no thread panics holding the cache's reads")
    }
}

/// What the collector's protection reads: the store, and its cache and the bucket's blobs when
/// it has a bucket.
#[derive(Debug, Clone)]
pub(crate) struct Protection {
    blobs: iroh_blobs::api::Store,
    bucket: Option<(Cache, Arc<Mutex<BTreeSet<Hash>>>)>,
    /// Each pass, counted.
    #[cfg(test)]
    pub(crate) passes: watch::Sender<u64>,
}

impl Protection {
    /// Returns the protection of `blobs`, evicting from `cache` what the bucket holds.
    pub(crate) fn new(
        blobs: &iroh_blobs::api::Store,
        bucket: Option<(Cache, Arc<Mutex<BTreeSet<Hash>>>)>,
    ) -> Protection {
        Protection {
            blobs: blobs.clone(),
            bucket,
            #[cfg(test)]
            passes: watch::Sender::new(0),
        }
    }

    /// Returns what the collector holds beyond `marked`, its own mark: every blob the records
    /// reach, but those [`Cache`] evicts.
    async fn protected(self, marked: HashSet<Hash>) -> Result<HashSet<Hash>> {
        #[cfg(test)]
        self.passes.send_modify(|passes| *passes += 1);
        let contents = kept::contents(&self.blobs).await?;
        let reached = kept::reach(&self.blobs, &contents).await?;
        let Some((cache, uploaded)) = &self.bucket else {
            return Ok(reached.into_iter().collect());
        };
        let roots: BTreeSet<Hash> = contents
            .iter()
            .filter(|content| content.format.is_hash_seq())
            .map(|content| content.hash)
            .collect();
        let uploaded = uploaded
            .lock()
            .expect("no thread panics holding the bucket's set")
            .clone();
        let evicted = cache
            .evicted(&self.blobs, &reached, &roots, &marked, &uploaded)
            .await?;
        Ok(reached.difference(&evicted).copied().collect())
    }
}

/// Returns the collector's protection callback over the protection `slot` holds: every blob
/// [`Protection`] holds, or, with the slot empty or dropped or a protection that fails, no pass.
///
/// The protection runs after the collector's mark, so a consumer that holds content by a
/// temporary tag until its record names it is seen in one or the other. The callback holds the
/// slot weakly: the collector runs on the store's own runtime, which lives until the store's last
/// handle drops, and the protection holds a handle.
pub(crate) fn protect(slot: Weak<Mutex<Option<Protection>>>) -> ProtectCb {
    Arc::new(move |live| {
        let protection = slot.upgrade().and_then(|slot| {
            slot.lock()
                .expect("no thread panics holding the protection")
                .clone()
        });
        let marked = live.clone();
        let protected = protection.map(|protection| tokio::spawn(protection.protected(marked)));
        Box::pin(async move {
            let Some(protected) = protected else {
                return ProtectOutcome::Abort;
            };
            match protected.await {
                Ok(Ok(protected)) => {
                    live.extend(protected);
                    ProtectOutcome::Continue
                }
                Ok(Err(error)) => {
                    warn!(error = %identity::Report::new(&error), "failed to read what the store keeps");
                    ProtectOutcome::Abort
                }
                Err(_) => ProtectOutcome::Abort,
            }
        })
    })
}
