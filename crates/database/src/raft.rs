//! Raft, through openraft: its types, its log and its state machine over the [`Store`], and the
//! snapshot file.
//!
//! The snapshot is one file, `snapshot` in the instance's directory: a frame of openraft's
//! metadata, then the frames of the state ([`View::write`]). It is what a member that is too far
//! behind installs, and what a backup of the directory keeps. A member builds one every
//! [`SNAPSHOT`] entries, and every hour.

use std::fmt::Debug;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write as _};
use std::ops::{Bound, RangeBounds};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{Stream, StreamExt as _, TryStreamExt as _};
use openraft::rt::deterministic_rng::DeterministicRng;
use openraft::storage::{EntryResponder, IOFlushed, LogState, RaftLogStorage, RaftStateMachine};
use openraft::type_config::alias;
use openraft::{EntryPayload, OptionalSend, RaftLogReader, RaftSnapshotBuilder, SnapshotPolicy};
use openraft_rt_tokio::TokioRuntime;
use schema::Name;
use schema::database::Hash;
use tokio::sync::mpsc;

use crate::store::{Applied, Command, Store, View, read_frame, write_frame};

openraft::declare_raft_types!(
    /// The types of the database's Raft group.
    pub(crate) Config:
        D = Command,
        R = Applied,
        NodeId = u64,
        Node = Name,
        AsyncRuntime = DeterministicRng<TokioRuntime>,
);

/// The database's Raft group, as one member runs it.
pub(crate) type Raft = openraft::Raft<Config, StateMachine>;
/// The id of an entry of the Raft log.
pub(crate) type LogId = alias::LogIdOf<Config>;
/// A vote of Raft.
pub(crate) type Vote = alias::VoteOf<Config>;
/// An entry of the Raft log.
pub(crate) type Entry = alias::EntryOf<Config>;
/// The voters and learners of the group.
pub(crate) type Membership = alias::MembershipOf<Config>;
/// A membership and the entry that holds it.
pub(crate) type StoredMembership = alias::StoredMembershipOf<Config>;
/// What a snapshot holds.
pub(crate) type SnapshotMeta = alias::SnapshotMetaOf<Config>;
/// A snapshot and its file.
pub(crate) type Snapshot = alias::SnapshotOf<Config, SnapshotFile>;

/// The number of entries after which a member builds a snapshot.
pub(crate) const SNAPSHOT: u64 = 1000;

/// Returns the configuration of the group: a heartbeat every half second, an election after 1.5
/// to 3 seconds without one, pre-votes, and a snapshot every [`SNAPSHOT`] entries.
pub(crate) fn config() -> Arc<openraft::Config> {
    let config = openraft::Config {
        cluster_name: "locket".to_owned(),
        heartbeat_interval: 500,
        election_timeout_min: 1500,
        election_timeout_max: 3000,
        install_snapshot_timeout: 60_000,
        snapshot_policy: SnapshotPolicy::LogsSinceLast(SNAPSHOT),
        max_in_snapshot_log_to_keep: 100,
        enable_pre_vote: Some(true),
        ..openraft::Config::default()
    };
    Arc::new(
        config
            .validate()
            .expect("the database's Raft configuration is valid"),
    )
}

/// Starts the member `node` of the group over `store`, with `network`, in `directory`. Its
/// randomness is drawn from `seed`. Each body an applied event names is sent on `named`.
///
/// # Errors
///
/// Returns openraft's failure to start.
pub(crate) async fn start(
    node: u64,
    store: Arc<Store>,
    directory: PathBuf,
    network: crate::network::Network,
    named: mpsc::UnboundedSender<(Hash, u64)>,
    seed: u64,
) -> Result<Raft, openraft::errors::RaftError<Config, openraft::ConfigError>> {
    let machine = StateMachine {
        store: Arc::clone(&store),
        directory,
        named,
    };
    let started = Raft::new(node, config(), network, Log(store), machine);
    DeterministicRng::<TokioRuntime>::scope(seed, started).await
}

/// Returns `error` as the I/O error openraft takes.
fn io(error: crate::Error) -> io::Error {
    io::Error::other(error)
}

/// The Raft log and vote, in the store.
#[derive(Clone)]
pub(crate) struct Log(Arc<Store>);

impl RaftLogReader<Config> for Log {
    async fn try_get_log_entries<R: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: R,
    ) -> Result<Vec<Entry>, io::Error> {
        let from = match range.start_bound() {
            Bound::Included(start) => *start,
            Bound::Excluded(start) => start + 1,
            Bound::Unbounded => 0,
        };
        let until = match range.end_bound() {
            Bound::Included(end) => end + 1,
            Bound::Excluded(end) => *end,
            Bound::Unbounded => u64::MAX,
        };
        crate::blocking(|| self.0.entries(from, until)).map_err(io)
    }

    async fn read_vote(&mut self) -> Result<Option<Vote>, io::Error> {
        self.0.vote().map_err(io)
    }
}

impl RaftLogStorage<Config> for Log {
    type LogReader = Log;

    async fn get_log_state(&mut self) -> Result<LogState<Config>, io::Error> {
        let (last_purged_log_id, last_log_id) = self.0.log_state().map_err(io)?;
        Ok(LogState {
            last_purged_log_id,
            last_log_id,
        })
    }

    async fn get_log_reader(&mut self) -> Log {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote) -> Result<(), io::Error> {
        self.0.save_vote(vote).map_err(io)
    }

    async fn save_committed(&mut self, committed: Option<LogId>) -> Result<(), io::Error> {
        self.0.save_committed(committed.as_ref()).map_err(io)
    }

    async fn read_committed(&mut self) -> Result<Option<LogId>, io::Error> {
        self.0.committed().map_err(io)
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<Config>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let appended = crate::blocking(|| self.0.append(entries)).map_err(io);
        let flushed = (appended.as_ref().copied())
            .map_err(|error| io::Error::new(error.kind(), error.to_string()));
        callback.io_completed(flushed);
        appended
    }

    async fn truncate_after(&mut self, last: Option<LogId>) -> Result<(), io::Error> {
        crate::blocking(|| self.0.truncate_after(last.as_ref())).map_err(io)
    }

    async fn purge(&mut self, upto: LogId) -> Result<(), io::Error> {
        crate::blocking(|| self.0.purge(&upto)).map_err(io)
    }
}

/// The state machine: the store's state, built by applying each command.
pub(crate) struct StateMachine {
    store: Arc<Store>,
    /// The instance's directory, which holds the snapshot.
    directory: PathBuf,
    named: mpsc::UnboundedSender<(Hash, u64)>,
}

/// A snapshot's file.
#[derive(Debug, Clone)]
pub(crate) struct SnapshotFile {
    pub(crate) path: PathBuf,
}

/// Returns the path of the current snapshot in `directory`.
pub(crate) fn snapshot_path(directory: &Path) -> PathBuf {
    directory.join("snapshot")
}

impl RaftStateMachine<Config> for StateMachine {
    type SnapshotData = SnapshotFile;
    type SnapshotBuilder = Builder;

    async fn applied_state(&mut self) -> Result<(Option<LogId>, StoredMembership), io::Error> {
        self.store.applied_state().map_err(io)
    }

    async fn apply<S>(&mut self, mut entries: S) -> Result<(), io::Error>
    where
        S: Stream<Item = Result<EntryResponder<Config>, io::Error>> + Unpin + OptionalSend,
    {
        let mut answered = Vec::new();
        while let Some((entry, responder)) = entries.try_next().await? {
            let store = &self.store;
            let applied = crate::blocking(|| match entry.payload {
                EntryPayload::Blank => store.apply_blank(&entry.log_id).map(|()| Applied::Done),
                EntryPayload::Membership(membership) => store
                    .apply_membership(&entry.log_id, membership)
                    .map(|()| Applied::Done),
                EntryPayload::Normal(command) => {
                    let (applied, named) = store.apply(&entry.log_id, &command)?;
                    for body in named {
                        self.named.send(body).ok();
                    }
                    Ok(applied)
                }
            })
            .map_err(io)?;
            answered.push((responder, applied));
        }
        crate::blocking(|| self.store.persist()).map_err(io)?;
        for (responder, applied) in answered {
            if let Some(responder) = responder {
                responder.send(applied);
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Builder {
        Builder {
            view: self.store.view(),
            directory: self.directory.clone(),
        }
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMeta,
        snapshot: SnapshotFile,
    ) -> Result<(), io::Error> {
        crate::blocking(|| {
            let mut read = BufReader::new(File::open(&snapshot.path)?);
            let read_meta = read_frame::<SnapshotMeta>(&mut read).map_err(io)?;
            if read_meta.as_ref() != Some(meta) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "snapshot file does not hold its metadata",
                ));
            }
            self.store
                .install(&mut read, meta.last_log_id, &meta.last_membership)
                .map_err(io)?;
            self.store.persist().map_err(io)?;
            std::fs::rename(&snapshot.path, snapshot_path(&self.directory))?;
            File::open(&self.directory)?.sync_all()
        })?;
        for body in self.store.held().map_err(io)? {
            self.named.send(body).ok();
        }
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot>, io::Error> {
        let path = snapshot_path(&self.directory);
        crate::blocking(|| {
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            let meta = read_frame::<SnapshotMeta>(&mut BufReader::new(file)).map_err(io)?;
            Ok(meta.map(|meta| Snapshot {
                meta,
                snapshot: SnapshotFile { path },
            }))
        })
    }
}

/// Builds a snapshot from a view of the store.
pub(crate) struct Builder {
    view: View,
    directory: PathBuf,
}

impl RaftSnapshotBuilder<Config> for Builder {
    type SnapshotData = SnapshotFile;

    async fn build_snapshot(&mut self) -> Result<Snapshot, io::Error> {
        let (last_log_id, last_membership) = self.view.applied_state().map_err(io)?;
        let meta = SnapshotMeta {
            last_log_id,
            last_membership,
        };
        let path = snapshot_path(&self.directory);
        crate::blocking(|| {
            let building = self.directory.join("snapshot.building");
            let mut write = BufWriter::new(File::create(&building)?);
            write_frame(&mut write, &meta).map_err(io)?;
            self.view.write(&mut write).map_err(io)?;
            write.flush()?;
            write.get_ref().sync_all()?;
            std::fs::rename(&building, &path)?;
            File::open(&self.directory)?.sync_all()
        })?;
        Ok(Snapshot {
            meta,
            snapshot: SnapshotFile { path },
        })
    }
}

/// Returns the bytes of the snapshot file at `path`, in chunks.
///
/// # Errors
///
/// Returns the failure to open the file.
pub(crate) fn chunks(
    path: &Path,
) -> io::Result<futures::stream::BoxStream<'static, schema::Result<bytes::Bytes>>> {
    let file = crate::blocking(|| File::open(path))?;
    let read = Some(BufReader::with_capacity(1 << 16, file));
    let chunks = futures::stream::unfold(read, |read| async move {
        use std::io::BufRead as _;
        let mut read = read?;
        let chunk = crate::blocking(|| read.fill_buf().map(bytes::Bytes::copy_from_slice));
        match chunk {
            Ok(chunk) if chunk.is_empty() => None,
            Ok(chunk) => {
                read.consume(chunk.len());
                Some((Ok(chunk), Some(read)))
            }
            Err(error) => {
                let failed = schema::Error::Retry(format!("failed to read the snapshot: {error}"));
                Some((Err(failed), None))
            }
        }
    });
    Ok(chunks.boxed())
}
