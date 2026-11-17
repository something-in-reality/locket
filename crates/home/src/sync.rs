//! One home on one host: [`Home`], which keeps its directory and its document in step through
//! [`Home::reconcile`], the one path every change takes, and its document in step with each
//! peer's through iroh-docs' set reconciliation, run after every entry this host writes.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{StreamExt as _, TryStreamExt as _};
use identity::Format as _;
use ignore::WalkBuilder;
use iroh::{Endpoint, EndpointAddr, EndpointId};
use iroh_blobs::Hash;
use iroh_blobs::api::Store;
use iroh_blobs::api::blobs::BlobStatus;
use iroh_blobs::api::downloader::Downloader;
use iroh_docs::actor::SyncHandle;
use iroh_docs::api::Doc;
use iroh_docs::engine::LiveEvent;
use iroh_docs::net::ConnectError;
use iroh_docs::store::Query;
use iroh_docs::{AuthorId, Entry, NamespaceId};
use notify_debouncer_full::notify::{EventKind, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, new_debouncer};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{mpsc, watch};

use crate::error::{Error, Result};
use crate::version::{Node, Version};

/// The ignore file read in every directory, above `.gitignore` in precedence.
pub(crate) const IGNORE: &str = ".belmontignore";

/// The quiet period after which the watcher reports a path.
const DEBOUNCE: Duration = Duration::from_millis(100);

/// The number of paths reconciled at once.
const CONCURRENCY: usize = 32;

/// The number of changes taken from the queue before it is read again, so that a local change
/// waits behind at most this many others.
const CHUNK: usize = CONCURRENCY * 8;

/// The largest blob read as a [`Version`].
const VERSION_LIMIT: u64 = 64 * 1024;

/// The first wait before a failed sync with a peer runs again; each further failure doubles it,
/// up to the full pass's period.
const RETRY: Duration = Duration::from_secs(1);

/// A change that touches paths, relative to the root. Local changes order first.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Change {
    /// The disk changed at or below the path.
    Local(PathBuf),
    /// An author wrote an entry for the path, naming the version of this hash.
    Remote(PathBuf, AuthorId, Hash),
}

/// What this host last reconciled at a path: what the disk held, the hash of the version this
/// host held, and the hash each author's entry named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Last {
    disk: Disk,
    held: Hash,
    entries: BTreeMap<AuthorId, Hash>,
}

/// The versions a host has read, by hash, over the blob store that holds them. Versions are
/// immutable, so an entry is never stale.
#[derive(Debug, Clone)]
pub(crate) struct Versions {
    store: Store,
    cache: Arc<Mutex<HashMap<Hash, Version>>>,
}

impl Versions {
    /// Returns the versions held in `store`.
    pub(crate) fn new(store: Store) -> Versions {
        Versions {
            store,
            cache: Arc::default(),
        }
    }

    /// Returns the version `hash` names, or `None` when the store lacks the whole blob or holds
    /// a blob too large to be one.
    async fn load(&self, hash: Hash) -> Result<Option<Version>> {
        if let Some(version) = self.cached(hash) {
            return Ok(Some(version));
        }
        let BlobStatus::Complete { size } = self.store.blobs().status(hash).await? else {
            return Ok(None);
        };
        if size > VERSION_LIMIT {
            return Ok(None);
        }
        let version = Version::decode(&self.store.blobs().get_bytes(hash).await?)?;
        self.insert(hash, version.clone());
        Ok(Some(version))
    }

    fn cached(&self, hash: Hash) -> Option<Version> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.get(&hash).cloned()
    }

    fn insert(&self, hash: Hash, version: Version) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.insert(hash, version);
    }

    /// Returns the content hashes the versions among `live` name, and keeps only those versions
    /// in the cache. A hash that names no version names no content.
    pub(crate) async fn contents(&self, live: &HashSet<Hash>) -> Vec<Hash> {
        let mut contents = Vec::new();
        for hash in live {
            if let Ok(Some(Version {
                node: Node::Regular { content, .. },
                ..
            })) = self.load(*hash).await
            {
                contents.push(content);
            }
        }
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|hash, _| live.contains(hash));
        contents
    }
}

/// A version an entry names: its hash, its encoded length, and the version.
#[derive(Debug, Clone)]
struct Held {
    hash: Hash,
    len: u64,
    version: Version,
}

/// What the disk holds at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Disk {
    Regular { size: u64, mode: u32, time: u64 },
    Symlink { target: Vec<u8>, time: u64 },
    Absent,
}

impl Disk {
    /// Reads what the disk holds at `path`, without following a symbolic link. A directory, or
    /// any other kind of file, holds no version.
    fn read(path: &Path) -> Result<Disk> {
        let metadata = match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Disk::Absent),
            metadata => metadata.map_err(Error::io(path))?,
        };
        let time = nanos(metadata.modified().map_err(Error::io(path))?);
        Ok(if metadata.is_symlink() {
            let target = std::fs::read_link(path).map_err(Error::io(path))?;
            Disk::Symlink {
                target: target.into_os_string().into_vec(),
                time,
            }
        } else if metadata.is_file() {
            Disk::Regular {
                size: metadata.len(),
                mode: metadata.mode() & 0o7777,
                time,
            }
        } else {
            Disk::Absent
        })
    }

    /// Returns whether the disk holds `version`: a regular file by its size, permission bits and
    /// modification time, a symbolic link by its target.
    fn holds(&self, version: Option<&Version>) -> bool {
        match (self, version.map(|version| (&version.node, version.time))) {
            (Disk::Absent, None | Some((Node::Removed, _))) => true,
            (
                Disk::Regular { size, mode, time },
                Some((
                    Node::Regular {
                        size: held_size,
                        mode: held_mode,
                        ..
                    },
                    held_time,
                )),
            ) => size == held_size && mode == held_mode && *time == held_time,
            (Disk::Symlink { target, .. }, Some((Node::Symlink { target: held }, _))) => {
                target == held
            }
            _ => false,
        }
    }
}

/// Returns `time` in nanoseconds since the Unix epoch.
fn nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
    })
}

/// Returns the key of `path`, relative to the root: its bytes, then a NUL byte, so that no key
/// is a prefix of another.
fn key(path: &Path) -> Vec<u8> {
    let mut key = path.as_os_str().as_bytes().to_vec();
    key.push(0);
    key
}

/// Returns the path `key` names, relative to the root.
fn path(key: &[u8]) -> Option<PathBuf> {
    key.strip_suffix(&[0])
        .map(|bytes| PathBuf::from(OsStr::from_bytes(bytes)))
}

/// Returns the path a change at `path` touches: an ignore file's directory, whose inclusion it
/// decides, and `path` itself otherwise.
fn touched(path: &Path) -> PathBuf {
    let ignore = path
        .file_name()
        .is_some_and(|name| name == IGNORE || name == ".gitignore");
    match path.parent() {
        Some(directory) if ignore => directory.to_owned(),
        _ => path.to_owned(),
    }
}

/// Returns the temporary path a file is written to before it is renamed to `path`.
fn temporary(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".belmont.{name}.tmp"))
}

/// Returns whether `path` is a temporary file [`temporary`] names.
fn is_temporary(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.starts_with(".belmont.") && name.ends_with(".tmp"))
}

/// One home on one host: its directory, its document, this host's author, and the peers it
/// syncs with.
#[derive(Debug)]
pub(crate) struct Home {
    pub(crate) root: PathBuf,
    /// The user and group that own the home's root, and every file and directory it writes.
    pub(crate) owner: (u32, u32),
    pub(crate) host: String,
    pub(crate) author: AuthorId,
    pub(crate) doc: Doc,
    /// The docs store, which runs the document's sync with a peer.
    pub(crate) sync: SyncHandle,
    pub(crate) endpoint: Endpoint,
    pub(crate) store: Store,
    pub(crate) versions: Versions,
    pub(crate) downloader: Downloader,
    pub(crate) peers: watch::Receiver<BTreeSet<EndpointId>>,
    pub(crate) excluded: BTreeSet<PathBuf>,
    pub(crate) rescan: Duration,
    /// For each path, what this host last reconciled there.
    pub(crate) last: Mutex<HashMap<PathBuf, Last>>,
}

impl Home {
    /// Runs the home: reconciles every path at the start, each path a change on disk or another
    /// host's entry touches, and every path again each `rescan`; and syncs the document with
    /// each peer at the start, after each entry this host writes, and each `rescan`. Returns only
    /// when it fails to subscribe or watch.
    pub(crate) async fn run(self) -> Result<()> {
        let (changed, changes) = mpsc::unbounded_channel();
        let (scheduled, _) = watch::channel(());

        // The docs actor waits on a full subscriber, so the events drain into the queue.
        let events = self.doc.subscribe().await?;
        let remote = changed.clone();
        let author = self.author;
        let written = scheduled.clone();
        let drain = events.try_for_each(move |event| {
            match event {
                LiveEvent::InsertLocal { .. } => {
                    written.send_replace(());
                }
                LiveEvent::InsertRemote { entry, .. } if entry.author() != author => {
                    if let Some(path) = path(entry.key()) {
                        let change = Change::Remote(path, entry.author(), entry.content_hash());
                        remote.send(change).ok();
                    }
                }
                _ => {}
            }
            std::future::ready(Ok(()))
        });

        let root = self.root.clone();
        let local = changed.clone();
        let mut watcher = new_debouncer(DEBOUNCE, None, move |result: DebounceEventResult| {
            for event in result.into_iter().flatten() {
                // inotify reports every open, the walk's own among them.
                if let EventKind::Access(_) = event.kind {
                    continue;
                }
                if event.need_rescan() {
                    local.send(Change::Local(PathBuf::new())).ok();
                }
                for path in &event.paths {
                    if let Ok(relative) = path.strip_prefix(&root) {
                        local.send(Change::Local(touched(relative))).ok();
                    }
                }
            }
        })?;
        watcher.watch(&self.root, RecursiveMode::Recursive)?;

        let drain = async { drain.await.map_err(Error::from) };
        let synced = async {
            self.synced(&scheduled).await;
            Ok(())
        };
        tokio::try_join!(drain, self.work(changes, &scheduled), synced).map(|_| ())
    }

    /// Works the queue of `changes`, local ones first, a chunk at a time, and adds a full pass
    /// at the start and each `rescan`, each with a sync with the peers through `scheduled`.
    /// Returns only when a reconcile fails outside a path.
    async fn work(
        &self,
        mut changes: mpsc::UnboundedReceiver<Change>,
        scheduled: &watch::Sender<()>,
    ) -> Result<()> {
        let mut ticks = tokio::time::interval(self.rescan);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut pending = BTreeSet::new();
        loop {
            if pending.is_empty() {
                tokio::select! {
                    Some(change) = changes.recv() => { pending.insert(change); }
                    _ = ticks.tick() => {
                        scheduled.send_replace(());
                        pending.insert(Change::Local(PathBuf::new()));
                    }
                }
            }
            while let Ok(change) = changes.try_recv() {
                pending.insert(change);
            }
            let rest = match pending.iter().nth(CHUNK).cloned() {
                Some(first) => pending.split_off(&first),
                None => BTreeSet::new(),
            };
            let chunk = std::mem::replace(&mut pending, rest);
            pending.extend(self.touch(chunk).await?);
        }
    }

    /// Keeps one [`sync_with`] loop per peer, following the peers, each notified by `scheduled`.
    async fn synced(&self, scheduled: &watch::Sender<()>) {
        let mut peers = self.peers.clone();
        let mut tasks = tokio::task::JoinSet::new();
        let mut loops: HashMap<EndpointId, tokio::task::AbortHandle> = HashMap::new();
        loop {
            let current = peers.borrow_and_update().clone();
            loops.retain(|peer, task| {
                let kept = current.contains(peer);
                if !kept {
                    task.abort();
                }
                kept
            });
            for peer in current {
                loops.entry(peer).or_insert_with(|| {
                    let mut scheduled = scheduled.subscribe();
                    scheduled.mark_changed();
                    tasks.spawn(sync_with(
                        self.endpoint.clone(),
                        self.sync.clone(),
                        self.doc.id(),
                        peer,
                        scheduled,
                        self.rescan,
                    ))
                });
            }
            while tasks.try_join_next().is_some() {}
            if peers.changed().await.is_err() {
                // The peers are final: the loops run until `scheduled` closes.
                while tasks.join_next().await.is_some() {}
                return;
            }
        }
    }

    /// Reconciles each path `changes` touch, [`CONCURRENCY`] at a time: a local change's paths at
    /// or below it, on disk and in the document, and a remote change's path. A path that is
    /// excluded, or that is on disk and the ignore rules exclude, stays as it is. Returns the
    /// conflict copies it wrote, as local changes.
    async fn touch(&self, changes: BTreeSet<Change>) -> Result<BTreeSet<Change>> {
        let touched = changes
            .iter()
            .map(|change| match change {
                Change::Local(path) | Change::Remote(path, ..) => path.clone(),
            })
            .collect();
        let start = std::time::Instant::now();
        let included = self.scan(touched).await?;
        let mut paths = BTreeSet::new();
        for change in changes {
            match change {
                Change::Remote(path, author, hash) => {
                    if !self.acknowledged(&path, author, hash) {
                        paths.insert(path);
                    }
                }
                // The echo of this host's own write, or of a read it published, changes nothing:
                // another host's entry arrives as its own change.
                Change::Local(under) if self.holds(&under) => {}
                Change::Local(under) => {
                    let mut entries: BTreeMap<PathBuf, BTreeMap<AuthorId, Hash>> = included
                        .iter()
                        .filter(|path| path.starts_with(&under))
                        .map(|path| (path.clone(), BTreeMap::new()))
                        .collect();
                    let prefix = under.as_os_str().as_bytes().to_vec();
                    let listed = self.doc.get_many(Query::key_prefix(prefix)).await?;
                    let mut listed = std::pin::pin!(listed);
                    while let Some(entry) = listed.try_next().await? {
                        if let Some(path) = path(entry.key())
                            && path.starts_with(&under)
                        {
                            let authors = entries.entry(path).or_default();
                            authors.insert(entry.author(), entry.content_hash());
                        }
                    }
                    let changed = entries
                        .into_iter()
                        .filter(|(path, entries)| !self.unchanged(path, entries))
                        .map(|(path, _)| path);
                    paths.extend(changed);
                }
            }
        }
        let paths = paths.into_iter().filter(|path| {
            !self
                .excluded
                .iter()
                .any(|excluded| path.starts_with(excluded))
                && (included.contains(path)
                    || std::fs::symlink_metadata(self.root.join(path)).is_err())
        });
        let paths: Vec<PathBuf> = paths.collect();
        let count = paths.len();
        let conflicts = futures_util::stream::iter(paths)
            .map(|path| async move {
                self.reconcile(&path).await.unwrap_or_else(|error| {
                    tracing::warn!(path = %path.display(), "reconciling failed: {error}");
                    None
                })
            })
            .buffer_unordered(CONCURRENCY)
            .filter_map(|conflict| std::future::ready(conflict.map(Change::Local)))
            .collect()
            .await;
        tracing::debug!(paths = count, elapsed = ?start.elapsed(), "reconciled");
        Ok(conflicts)
    }

    /// Returns the regular files and symbolic links at or below one of `touched` the ignore rules
    /// include: [`IGNORE`] then `.gitignore`, read in every directory, with hidden files and
    /// `.git` included. Without [`IGNORE`] at the root, none. One walk from the root visits the
    /// touched paths, their ancestors, and what lies below them.
    async fn scan(&self, touched: Vec<PathBuf>) -> Result<BTreeSet<PathBuf>> {
        let root = self.root.clone();
        if !root.join(IGNORE).is_file() || touched.is_empty() {
            return Ok(BTreeSet::new());
        }
        let walk = move || {
            let touched: BTreeSet<PathBuf> = touched.iter().map(|path| root.join(path)).collect();
            let ancestors: BTreeSet<PathBuf> = touched
                .iter()
                .flat_map(|path| path.ancestors().map(Path::to_owned))
                .collect();
            WalkBuilder::new(&root)
                .standard_filters(false)
                .git_ignore(true)
                .require_git(false)
                .add_custom_ignore_filename(IGNORE)
                .filter_entry(move |entry| {
                    let path = entry.path();
                    !is_temporary(path)
                        && (ancestors.contains(path)
                            || path.ancestors().any(|above| touched.contains(above)))
                })
                .build()
                .filter_map(std::result::Result::ok)
                .filter(|entry| {
                    entry
                        .file_type()
                        .is_some_and(|kind| kind.is_file() || kind.is_symlink())
                })
                .filter_map(|entry| Some(entry.path().strip_prefix(&root).ok()?.to_owned()))
                .collect()
        };
        tokio::task::spawn_blocking(walk)
            .await
            .map_err(|error| Error::io(&self.root)(error.into()))
    }

    /// Reconciles `path`, relative to the root: publishes what the disk holds when it differs
    /// from this host's version, then moves the disk to the version that wins among those no
    /// other dominates, and acknowledges it. Returns the conflict copy it wrote, when this host's
    /// version lost to a concurrent one with other content.
    async fn reconcile(&self, path: &Path) -> Result<Option<PathBuf>> {
        let key = key(path);
        let full = self.root.join(path);
        let entries: Vec<Entry> = self
            .doc
            .get_many(Query::key_exact(&key))
            .await?
            .try_collect()
            .await?;
        let (mine, theirs): (Vec<&Entry>, Vec<&Entry>) = entries
            .iter()
            .partition(|entry| entry.author() == self.author);
        let mut mine = match mine.first() {
            Some(entry) => Some(self.held(entry).await?),
            None => None,
        };

        let disk = Disk::read(&full)?;
        if !disk.holds(mine.as_ref().map(|held| &held.version)) {
            mine = Some(self.publish(path, &disk, mine.as_ref()).await?);
        }

        // The disk moves only once every host's version is known.
        let mut candidates = Vec::with_capacity(theirs.len() + 1);
        for entry in theirs {
            candidates.push(self.held(entry).await?);
        }
        candidates.extend(mine.clone());
        let Some(target) = candidates
            .iter()
            .filter(|held| {
                !candidates
                    .iter()
                    .any(|other| other.version.vector > held.version.vector)
            })
            .max_by_key(|held| (held.version.precedence(), held.hash))
        else {
            return Ok(None);
        };
        let mine = mine.as_ref();
        let mut entries: BTreeMap<AuthorId, Hash> = entries
            .iter()
            .map(|entry| (entry.author(), entry.content_hash()))
            .collect();
        if let Some(mine) = mine.filter(|mine| mine.hash == target.hash) {
            entries.insert(self.author, mine.hash);
            self.record(path, disk, mine.hash, entries);
            return Ok(None);
        }
        let conflict = mine
            .filter(|mine| {
                mine.version.node != Node::Removed
                    && mine.version.node != target.version.node
                    && mine.version.vector.partial_cmp(&target.version.vector)
                        != Some(Ordering::Less)
            })
            .map(|_| self.conflict(&full));
        let mine = mine.map(|mine| &mine.version);
        let Some(written) = self
            .apply(&full, mine, &target.version, conflict.as_deref())
            .await?
        else {
            return Ok(None);
        };
        self.doc
            .set_hash(self.author, key, target.hash, target.len)
            .await?;
        entries.insert(self.author, target.hash);
        self.record(path, written, target.hash, entries);
        Ok(conflict.and_then(|conflict| Some(conflict.strip_prefix(&self.root).ok()?.to_owned())))
    }

    /// Returns whether `path` holds what this host last reconciled there: the same disk state
    /// and the same entry of every author.
    fn unchanged(&self, path: &Path, entries: &BTreeMap<AuthorId, Hash>) -> bool {
        let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.get(path).is_some_and(|last| {
            last.entries == *entries
                && Disk::read(&self.root.join(path)).is_ok_and(|disk| disk == last.disk)
        })
    }

    /// Returns whether the disk at `path` holds what this host last reconciled there.
    fn holds(&self, path: &Path) -> bool {
        let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.get(path).is_some_and(|last| {
            Disk::read(&self.root.join(path)).is_ok_and(|disk| disk == last.disk)
        })
    }

    /// Returns whether `author`'s entry of `hash` at `path` names the version this host holds, and
    /// records the entry when it does.
    fn acknowledged(&self, path: &Path, author: AuthorId, hash: Hash) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        match last.get_mut(path) {
            Some(last) if last.held == hash => {
                last.entries.insert(author, hash);
                true
            }
            _ => false,
        }
    }

    /// Records that `path` holds `disk`, this host the version of `held`, and each author the
    /// entry `entries` names.
    fn record(&self, path: &Path, disk: Disk, held: Hash, entries: BTreeMap<AuthorId, Hash>) {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let record = Last {
            disk,
            held,
            entries,
        };
        last.insert(path.to_owned(), record);
    }

    /// Publishes what the disk holds at `path` as this host's next version after `mine`.
    async fn publish(&self, path: &Path, disk: &Disk, mine: Option<&Held>) -> Result<Held> {
        let vector = mine
            .map(|held| held.version.vector.clone())
            .unwrap_or_default()
            .incremented(self.author);
        let mut content = None;
        let (node, time) = match disk {
            Disk::Regular { mode, time, .. } => {
                let tag = self.store.add_path(self.root.join(path)).temp_tag().await?;
                let BlobStatus::Complete { size } = self.store.blobs().status(tag.hash()).await?
                else {
                    return Err(Error::io(self.root.join(path))(
                        ErrorKind::UnexpectedEof.into(),
                    ));
                };
                let node = Node::Regular {
                    content: tag.hash(),
                    size,
                    mode: *mode,
                };
                content = Some(tag);
                (node, *time)
            }
            Disk::Symlink { target, time } => (
                Node::Symlink {
                    target: target.clone(),
                },
                *time,
            ),
            Disk::Absent => (Node::Removed, nanos(SystemTime::now())),
        };
        let version = Version { node, time, vector };
        let bytes = version.encode();
        let len = bytes.len() as u64;
        let tag = self.store.add_bytes(bytes).temp_tag().await?;
        self.doc
            .set_hash(self.author, key(path), tag.hash(), len)
            .await?;
        drop(content);
        self.versions.insert(tag.hash(), version.clone());
        Ok(Held {
            hash: tag.hash(),
            len,
            version,
        })
    }

    /// Writes `version` to `full` when the disk still holds `mine`: the new file goes to a
    /// temporary path, the file the disk holds is renamed to `conflict`, then the new file
    /// replaces it. Returns what it wrote, as the disk holds it, or `None` when the disk changed.
    async fn apply(
        &self,
        full: &Path,
        mine: Option<&Version>,
        version: &Version,
        conflict: Option<&Path>,
    ) -> Result<Option<Disk>> {
        let temporary = temporary(full);
        if let Some(parent) = full.parent() {
            self.create_dirs(parent).map_err(Error::io(parent))?;
        }
        match &version.node {
            Node::Regular { content, mode, .. } => {
                self.fetch(*content).await?;
                let written = async {
                    let mut file = tokio::fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .mode(0o600)
                        .open(&temporary)
                        .await?;
                    tokio::io::copy(&mut self.store.blobs().reader(*content), &mut file).await?;
                    file.flush().await?;
                    file.set_permissions(std::fs::Permissions::from_mode(*mode))
                        .await?;
                    self.own(&temporary)?;
                    let time = UNIX_EPOCH + Duration::from_nanos(version.time);
                    file.into_std().await.set_modified(time)
                };
                written.await.map_err(Error::io(&temporary))?;
            }
            Node::Symlink { target } => {
                tokio::fs::remove_file(&temporary).await.ok();
                tokio::fs::symlink(OsStr::from_bytes(target), &temporary)
                    .await
                    .map_err(Error::io(&temporary))?;
                self.own(&temporary).map_err(Error::io(&temporary))?;
            }
            Node::Removed => {}
        }
        if !Disk::read(full)?.holds(mine) {
            tracing::debug!(path = %full.display(), "the disk changed before the write");
            tokio::fs::remove_file(&temporary).await.ok();
            return Ok(None);
        }
        let written = match version.node {
            Node::Removed => Disk::Absent,
            _ => Disk::read(&temporary)?,
        };
        if let Some(conflict) = conflict {
            tokio::fs::rename(full, conflict)
                .await
                .map_err(Error::io(full))?;
        }
        match version.node {
            Node::Removed => match tokio::fs::remove_file(full).await {
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                removed => removed.map_err(Error::io(full))?,
            },
            _ => tokio::fs::rename(&temporary, full)
                .await
                .map_err(Error::io(full))?,
        }
        Ok(Some(written))
    }

    /// Creates each missing directory from the root down to `dir`, owned as the root is.
    fn create_dirs(&self, dir: &Path) -> std::io::Result<()> {
        let Ok(relative) = dir.strip_prefix(&self.root) else {
            return std::fs::create_dir_all(dir);
        };
        let mut path = self.root.clone();
        for component in relative.components() {
            path.push(component);
            match std::fs::create_dir(&path) {
                Ok(()) => self.own(&path)?,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Gives `path`, itself and not a link's target, the owner of the home's root.
    fn own(&self, path: &Path) -> std::io::Result<()> {
        let (user, group) = self.owner;
        std::os::unix::fs::lchown(path, Some(user), Some(group))
    }

    /// Returns the version `entry` names, fetched from the peers when the store lacks it.
    async fn held(&self, entry: &Entry) -> Result<Held> {
        let hash = entry.content_hash();
        let version = match self.versions.load(hash).await? {
            Some(version) => version,
            None => {
                self.fetch(hash).await?;
                self.versions
                    .load(hash)
                    .await?
                    .ok_or(Error::NotVersion { hash })?
            }
        };
        Ok(Held {
            hash,
            len: entry.content_len(),
            version,
        })
    }

    /// Fetches the blob `hash` from the peers when the store lacks it.
    async fn fetch(&self, hash: Hash) -> Result<()> {
        if self.store.blobs().has(hash).await? {
            return Ok(());
        }
        let peers: Vec<EndpointId> = self.peers.borrow().iter().copied().collect();
        self.downloader
            .download(hash, peers)
            .await
            .map_err(|source| Error::Fetch {
                hash,
                source: source.into(),
            })
    }

    /// Returns the path the file at `full` moves to when its version loses a conflict:
    /// `<name>.conflict-<host>`, then `-<n>` from 2 when that exists.
    fn conflict(&self, full: &Path) -> PathBuf {
        let name = full.file_name().unwrap_or_default().to_string_lossy();
        let base = format!("{name}.conflict-{}", self.host);
        std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base}-{n}")))
            .map(|name| full.with_file_name(name))
            .find(|candidate| std::fs::symlink_metadata(candidate).is_err())
            .unwrap_or_else(|| full.with_file_name(base))
    }
}

/// Syncs the document `namespace` with `peer` each time `scheduled` changes, however often it
/// changed while a sync ran, and again after a failed sync, waiting [`RETRY`], doubled per
/// failure up to `rescan`. Returns when `scheduled`'s sender is dropped.
async fn sync_with(
    endpoint: Endpoint,
    sync: SyncHandle,
    namespace: NamespaceId,
    peer: EndpointId,
    mut scheduled: watch::Receiver<()>,
    rescan: Duration,
) {
    let mut retry = RETRY;
    while scheduled.changed().await.is_ok() {
        let address = EndpointAddr::new(peer);
        match iroh_docs::net::connect_and_sync(&endpoint, &sync, namespace, address, None).await {
            // The dialing side reports the close of a finished sync as a failure (iroh-docs #122).
            Ok(_) | Err(ConnectError::Close { .. }) => retry = RETRY,
            Err(error) => {
                tracing::debug!(%peer, "syncing failed: {error:#}");
                tokio::select! {
                    () = tokio::time::sleep(retry) => {}
                    _ = scheduled.changed() => {}
                }
                scheduled.mark_changed();
                retry = (retry * 2).min(rescan);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A key is the path's bytes then a NUL byte, so that no key prefixes another, and a key
    // without the NUL names no path.
    #[test]
    fn keys_end_in_nul() {
        assert_eq!(key(Path::new("notes")), b"notes\0");
        assert!(!key(Path::new("notes.txt")).starts_with(&key(Path::new("notes"))));
        assert_eq!(path(b"code/a\0"), Some(PathBuf::from("code/a")));
        assert_eq!(path(b"code/a"), None);
    }

    // A change to an ignore file touches its directory; any other change touches its path.
    #[test]
    fn an_ignore_file_touches_its_directory() {
        assert_eq!(touched(Path::new(IGNORE)), PathBuf::new());
        assert_eq!(touched(Path::new("code/.gitignore")), PathBuf::from("code"));
        assert_eq!(
            touched(Path::new("code/main.rs")),
            PathBuf::from("code/main.rs")
        );
    }
}
