//! [`Server`], the log on a `log` host: a Raft node over the host's store, which responds to the
//! log on every host and serves each subscription while it is the leader ([`subscription`]).

mod subscription;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use fjall::Database;
use futures::{SinkExt as _, StreamExt as _};
use openraft::async_runtime::watch::WatchReceiver as _;
use openraft::errors::{ClientWriteError, InitializeError, LinearizableReadError, RaftError};
use openraft::raft::SnapshotResponse;
use openraft::{
    ChangeMembers, Config, EmptyNode, LogIdOptionExt as _, LogIndexOptionExt as _, RaftMetrics,
    ReadPolicy, ServerState, SnapshotPolicy,
};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;
use wasmtime_wasi::HostWallClock;

use crate::consensus::{
    Command, Member, Outcome, Raft, Runtime, Snapshot, SnapshotMeta, Types, Vote, decode, encode,
    raft_seed, store_id,
};
use crate::entries::Entries;
use crate::error::{Error, Failure, Result};
use crate::event::{Configuration, Offset, Put};
use crate::machine::{MAX_KEY, Machine, blocking};
use crate::network::Network;
use crate::wire::{AppendReply, Hosts, Identity, Request, Rpc, framed};
use schema::declaration::{Declaration, Mode};
use schema::log::Conflict;
use schema::native::LOG;
use schema::{Name, Placement, Principal, Retention, TopicName};

/// The interval of the leader's heartbeats, in milliseconds.
const HEARTBEAT: u64 = 250;

/// The minimum and maximum time a follower waits for the leader before it becomes a candidate,
/// in milliseconds.
const ELECTION: (u64, u64) = (1_000, 2_000);

/// The maximum time a request of a snapshot's transfer takes, in milliseconds.
const SNAPSHOT_TRANSFER: u64 = 60_000;

/// The number of entries a store applies before it builds a snapshot and purges the entries the
/// snapshot covers.
const SNAPSHOT_AFTER: u64 = 10_000;

/// The maximum time a store waits for a leader, or for a quorum to commit an entry or confirm a
/// read, and that the `log` of a `log` host waits for its store to open.
pub(crate) const DEADLINE: Duration = Duration::from_secs(5);

/// The delays before a store again moves the log toward its configuration while a declared host
/// does not respond, after each consecutive attempt. They start at one second and double up to
/// ten seconds, with no limit on retries.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The minimum time between two expiries of the events older than their topic's period.
const EXPIRY: Duration = Duration::from_secs(60);

/// How often a store builds a snapshot, regardless of what it has applied since the last one.
/// The snapshot is a file under the directory's `snapshots`, written in full and then renamed,
/// so a backup of the host's persistent root copies it consistently even if it does not copy the
/// store's database consistently.
const SNAPSHOT_EVERY: Duration = Duration::from_hours(1);

/// The maximum size in bytes of an event's value, since each value passes whole through a
/// subscriber's memory. Larger content is stored as an object.
const MAX_VALUE: usize = 1 << 20;

/// The maximum size in bytes of the encoding of a batch, which is one entry synced to a majority.
const MAX_BATCH: usize = 16 << 20;

/// The log on a `log` host.
///
/// It is one node of the log's Raft group, whose members are the stores of the `log` hosts.
/// Every request goes to the leader, which proposes each append as one entry and confirms each
/// read with a quorum.
pub(crate) struct Server {
    inner: Arc<Inner>,
    /// The task that moves the log toward its configuration, aborted when the server is
    /// dropped.
    _converging: AbortOnDropHandle<()>,
}

/// The state of a [`Server`], which clients on its host reach directly.
pub(crate) struct Inner {
    member: Member,
    raft: Raft,
    machine: Machine,
    /// The other hosts, and the declaration that lists them and grants each author its topics.
    hosts: Hosts,
    /// The clock the server stamps events with.
    clock: Arc<dyn HostWallClock + Send + Sync>,
    configuration: watch::Sender<Configuration>,
    /// The stores Raft sends to that did not respond to their last RPC, as reported by the
    /// [`Network`].
    unreached: watch::Sender<BTreeSet<Member>>,
}

impl Server {
    /// Opens the log of `host` in `dir`, creating it if absent. The server reaches the other
    /// `log` hosts on `endpoint` at the ids `declaration` lists, admits each append and read by
    /// the author's grant in that declaration, and stamps events with the time of `clock`, in
    /// milliseconds since the Unix epoch.
    ///
    /// A store created in `dir` gets a new id derived from `seed`, the host and the clock's time,
    /// so if its directory is lost, the store that replaces it is a different member. Its Raft
    /// node draws its randomness from `seed` and the store. The server participates in the log
    /// once [`Server::configure`] sets its members.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] if the store cannot be opened, or Raft cannot recover from it.
    pub(crate) async fn open(
        dir: &Path,
        host: &str,
        endpoint: net::Endpoint,
        declaration: watch::Receiver<Option<Arc<Declaration>>>,
        clock: Arc<dyn HostWallClock + Send + Sync>,
        seed: u64,
    ) -> Result<Server> {
        let hosts = Hosts::new(endpoint, declaration);
        Server::start(dir, host, hosts, clock, seed, config()).await
    }

    /// Opens the log of `host` in `dir` like [`Server::open`], with the Raft configuration
    /// `config`.
    async fn start(
        dir: &Path,
        host: &str,
        hosts: Hosts,
        clock: Arc<dyn HostWallClock + Send + Sync>,
        seed: u64,
        config: Config,
    ) -> Result<Server> {
        let path = dir.join("store");
        let db = blocking(move || Database::builder(path).open().map_err(io::Error::other))
            .await
            .map_err(Error::Store)?;
        let entries = Entries::new(db.clone())?;
        let member = Member {
            host: host.to_owned(),
            store: (entries.store(store_id(seed, host, clock.now()))).map_err(Error::Store)?,
        };
        let dir = dir.to_owned();
        let machine = blocking(move || Machine::open(db, &dir))
            .await
            .map_err(Error::Store)?;
        let config = config
            .validate()
            .expect("the log's timings are a valid Raft configuration");
        let unreached = watch::Sender::default();
        let network = Network {
            hosts: hosts.clone(),
            unreached: unreached.clone(),
        };
        let made = Raft::new(
            member.clone(),
            Arc::new(config),
            network,
            entries,
            machine.clone(),
        );
        let raft = Runtime::scope(raft_seed(seed, member.store), made)
            .await
            .map_err(|error| Error::Store(io::Error::other(error)))?;
        let inner = Arc::new(Inner {
            member,
            raft,
            machine,
            hosts,
            clock,
            configuration: watch::channel(Configuration::default()).0,
            unreached,
        });
        let converging = tokio::spawn(converge(Arc::downgrade(&inner)));
        Ok(Server {
            inner,
            _converging: AbortOnDropHandle::new(converging),
        })
    }

    /// Applies the declaration's members and topics.
    ///
    /// If no member's store has a log, the first member initialises a new log of the members
    /// once each responds with its store's id. The leader changes the members to `members`, adding
    /// a member that responds with a new id as a new node, and applies each topic's retention.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] if the leader could not change the log in time; the server retries.
    /// [`Error::Store`] if the store failed.
    pub(crate) async fn configure(&self, configuration: Configuration) -> Result<()> {
        self.inner.configuration.send_replace(configuration.clone());
        let converged = self.inner.converge(&configuration).await;
        converged.map(drop).map_err(|failure| failure.read(None))
    }

    /// Stops the server's participation in the log. Raft shuts down, and the store closes once
    /// the server and its clients' references to it are dropped.
    pub(crate) async fn close(&self) {
        if let Err(error) = self.inner.raft.shutdown().await {
            tracing::warn!(host = %self.inner.member.host, error = %error, "Raft did not shut down");
        }
    }

    /// Returns a weak reference to the server's state, through which clients on its host reach
    /// it.
    pub(crate) fn downgrade(&self) -> Weak<Inner> {
        Arc::downgrade(&self.inner)
    }
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("member", &self.inner.member)
            .finish_non_exhaustive()
    }
}

/// Returns the configuration of the log's Raft group.
fn config() -> Config {
    Config {
        cluster_name: String::from("locket-log"),
        heartbeat_interval: HEARTBEAT,
        election_timeout_min: ELECTION.0,
        election_timeout_max: ELECTION.1,
        install_snapshot_timeout: SNAPSHOT_TRANSFER,
        snapshot_policy: SnapshotPolicy::LogsSinceLast(SNAPSHOT_AFTER),
        enable_pre_vote: Some(true),
        ..Config::default()
    }
}

/// Returns the leader named by `metrics`: another store, or this one once it accepts writes,
/// after a quorum has acknowledged it.
fn leader(metrics: &RaftMetrics<Types>) -> Option<Member> {
    let leader = metrics.current_leader.as_ref()?;
    let leads = metrics.state == ServerState::Leader && metrics.last_quorum_acked.is_some();
    (*leader != metrics.id || leads).then(|| leader.clone())
}

/// Moves the log toward its configuration while the server is open. Runs once, then again
/// whenever the configuration, Raft's state or members, or the set of stores responding to Raft
/// change; when an event of a topic with a period next expires; and, while the members are not
/// settled or the round fails, after the next delay of [`WAITS`]. Builds a snapshot every
/// [`SNAPSHOT_EVERY`].
async fn converge(inner: Weak<Inner>) {
    let Some(held) = inner.upgrade() else {
        return;
    };
    let mut configuration = held.configuration.subscribe();
    let mut raft = held.raft.server_metrics();
    let mut unreached = held.unreached.subscribe();
    drop(held);
    let mut snapshot = tokio::time::interval(SNAPSHOT_EVERY);
    snapshot.tick().await;
    let mut waits = WAITS.build();
    loop {
        let Some(held) = inner.upgrade() else {
            return;
        };
        let stated = configuration.borrow_and_update().clone();
        let converged = (held.converge(&stated).await).map_err(|failure| failure.read(None));
        if let Err(error) = &converged {
            tracing::warn!(member = %held.member, error = %error, "failed to converge log");
        }
        let due = match converged {
            Ok((true, expiry)) => {
                waits = WAITS.build();
                expiry
            }
            Ok((false, _)) | Err(_) => Some(waits.next().expect("the waits are without end")),
        };
        drop(held);
        let due = async {
            match due {
                Some(due) => tokio::time::sleep(due).await,
                None => std::future::pending().await,
            }
        };
        let changed = tokio::select! {
            biased;
            changed = configuration.changed() => changed.is_ok(),
            changed = raft.changed() => changed.is_ok(),
            changed = unreached.changed() => changed.is_ok(),
            _ = snapshot.tick() => {
                let Some(held) = inner.upgrade() else {
                    return;
                };
                if let Err(error) = held.raft.trigger().snapshot().await {
                    tracing::warn!(member = %held.member, %error, "failed to build a snapshot");
                }
                true
            }
            () = due => true,
        };
        if !changed {
            return;
        }
    }
}

impl Inner {
    /// Returns the clock's time in milliseconds since the Unix epoch.
    fn now(&self) -> u64 {
        u64::try_from(self.clock.now().as_millis()).unwrap_or(u64::MAX)
    }

    /// Initialises the log if no member has one. Then, if this store is the leader, changes the
    /// members and the topics' retention to match `configuration`, and expires the events older
    /// than their topic's period.
    ///
    /// The round identifies each declared host once, then repeatedly applies the change [`next`]
    /// returns and rereads Raft's members, until there is nothing left to change.
    ///
    /// Returns whether the members are settled, meaning every declared host responded or another
    /// store is responsible for changing the members, and the time until an event next expires,
    /// as returned by [`retain`](Inner::retain).
    async fn converge(
        &self,
        configuration: &Configuration,
    ) -> Result<(bool, Option<Duration>), Failure> {
        let identified = configuration
            .members
            .iter()
            .map(|host| async move { (host.clone(), self.identify(host).await.ok()) });
        let declared = futures::future::join_all(identified).await;
        let mut held = self.members(declared.into_iter().collect());
        while let Some(change) = next(
            &self.member,
            self.logged().await?,
            self.raft.as_leader().is_ok(),
            &held,
        ) {
            self.change(change).await?;
            held = self.members(held.declared);
        }
        let follows = self.logged().await? && self.raft.as_leader().is_err();
        let settled = follows || held.declared.values().all(Option::is_some);
        Ok((settled, self.retain(&configuration.topics).await?))
    }

    /// Returns the members known to this store's Raft node, with the store each host of
    /// `declared` responded with.
    fn members(&self, declared: BTreeMap<String, Option<(Member, bool)>>) -> Members {
        let threshold = self.raft.config().replication_lag_threshold;
        let metrics = self.raft.metrics();
        let metrics = metrics.borrow_watched();
        let membership = metrics.membership_config.membership();
        let learners: BTreeSet<Member> = membership.non_write_voter_ids().collect();
        let lags = |learner: &&Member| {
            let replication = metrics.replication.as_ref();
            let matched = replication.and_then(|replication| replication.get(*learner));
            matched.is_none_or(|matched| {
                let last = metrics.last_log_index.next_index();
                last.saturating_sub(matched.next_index()) > threshold
            })
        };
        Members {
            voters: membership.voter_ids().collect(),
            lagging: learners.iter().filter(lags).cloned().collect(),
            learners,
            joint: membership.get_joint_config().len() > 1,
            declared,
        }
    }

    /// Applies `change` to the log's members.
    async fn change(&self, change: Change) -> Result<(), Failure> {
        let unavailable = |error: &dyn fmt::Display| Failure::Unavailable(error.to_string());
        match change {
            Change::Begin(stores) => match self.raft.initialize(stores).await {
                Ok(()) | Err(RaftError::APIError(InitializeError::NotAllowed(_))) => Ok(()),
                Err(error) => Err(Failure::store(&error)),
            },
            Change::Learn(store) => {
                let added = self.raft.add_learner(store, EmptyNode::new(), false);
                let added = within(added).await?;
                added.map(drop).map_err(|error| unavailable(&error))
            }
            Change::Await(store) => {
                let lag = self.raft.config().replication_lag_threshold;
                let wait = self.raft.wait(Some(DEADLINE));
                let caught_up = wait.replication(store, None, lag).await;
                caught_up.map(drop).map_err(|error| unavailable(&error))
            }
            Change::Vote(stores) => {
                let changed = self
                    .raft
                    .change_membership(ChangeMembers::ReplaceAllVoters(stores), false);
                let changed = within(changed).await?;
                changed.map(drop).map_err(|error| unavailable(&error))
            }
            Change::Remove(stores) => {
                let removed = self
                    .raft
                    .change_membership(ChangeMembers::RemoveNodes(stores), false);
                let removed = within(removed).await?;
                removed.map(drop).map_err(|error| unavailable(&error))
            }
        }
    }

    /// Returns whether this store has a log, because it was initialised or a leader added it.
    async fn logged(&self) -> Result<bool, Failure> {
        let initialized = self.raft.is_initialized().await;
        initialized.map_err(|error| Failure::store(&error))
    }

    /// Returns the store on `host`, identified by the id it responds with, and whether it has a
    /// log.
    async fn identify(&self, host: &str) -> Result<(Member, bool), Failure> {
        if host == self.member.host {
            return Ok((self.member.clone(), self.logged().await?));
        }
        let unreachable = |error: &dyn fmt::Display| {
            Failure::Unavailable(format!("failed to identify store of `{host}`: {error}"))
        };
        let answer = within(self.hosts.send(host, &encode(&Request::Identify)))
            .await?
            .map_err(|error| unreachable(&error))?;
        let identity =
            decode::<Result<Identity, Failure>>(&answer).map_err(|error| unreachable(&error))??;
        let member = Member {
            host: host.to_owned(),
            store: identity.store,
        };
        Ok((member, identity.logged))
    }

    /// If this store is the leader, proposes each topic's retention where the log's differs, and
    /// an expiry for each topic with a period that contains older events.
    ///
    /// Returns the time until an event of a topic with a period next expires, at least
    /// [`EXPIRY`]; for a topic with no events, this is its period. Returns `None` if this store is
    /// not the leader or no topic has a period.
    async fn retain(
        &self,
        topics: &BTreeMap<TopicName, Retention>,
    ) -> Result<Option<Duration>, Failure> {
        if self.raft.as_leader().is_err() {
            return Ok(None);
        }
        let machine = self.machine.clone();
        let kept = blocking(move || machine.keeps()).await?;
        let named: BTreeSet<&TopicName> = topics.keys().chain(kept.keys()).collect();
        let mut next: Option<u64> = None;
        for topic in named {
            let keep = topics.get(topic).copied().unwrap_or(Retention::Forever);
            if kept.get(topic).copied().unwrap_or(Retention::Forever) != keep {
                let topic = topic.clone();
                self.propose(Command::Retention { topic, keep }).await?;
            }
            let Retention::Period(period) = keep else {
                continue;
            };
            let (period, now) = (period.saturating_mul(1000), self.now());
            let before = now.saturating_sub(period);
            let (machine, held) = (self.machine.clone(), topic.clone());
            let oldest = blocking(move || machine.oldest(&held)).await?;
            let expires = match oldest {
                Some(oldest) if oldest < before => {
                    let expire = Command::Expire {
                        topic: topic.clone(),
                        before,
                        author: self.own()?,
                        time: now,
                    };
                    self.propose(expire).await?;
                    0
                }
                Some(oldest) => oldest - before,
                None => period,
            };
            next = Some(next.map_or(expires, |next| next.min(expires)));
        }
        Ok(next.map(|next| Duration::from_millis(next).max(EXPIRY)))
    }

    /// Proposes `command` as one entry, and returns its outcome once this store has applied it.
    ///
    /// # Errors
    ///
    /// [`Failure::NotLeader`] if this store is not the leader; [`Failure::Unavailable`] if the
    /// entry was not committed in time, though it may still be committed.
    async fn propose(&self, command: Command) -> Result<Outcome, Failure> {
        match within(self.raft.client_write(command)).await? {
            Ok(response) => Ok(response.data),
            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(_))) => {
                Err(self.not_leading())
            }
            Err(RaftError::APIError(ClientWriteError::LogEntryDiscarded(_))) => Err(
                Failure::Unavailable(String::from("leader changed before entry was committed")),
            ),
            Err(error) => Err(Failure::store(&error)),
        }
    }

    /// Returns once a quorum confirms that this store is the leader and it has applied every
    /// previously committed entry.
    async fn linearize(&self) -> Result<(), Failure> {
        match within(self.raft.ensure_linearizable(ReadPolicy::ReadIndex)).await? {
            Ok(_) => Ok(()),
            Err(RaftError::APIError(LinearizableReadError::ForwardToLeader(_))) => {
                Err(self.not_leading())
            }
            Err(RaftError::APIError(LinearizableReadError::QuorumNotEnough(error))) => {
                Err(Failure::Unavailable(error.to_string()))
            }
            Err(error) => Err(Failure::store(&error)),
        }
    }

    /// Serves the single request carried by `stream`, which `from` opened. Reads its frame and
    /// writes the response, or each page of the requested subscription until the stream ends. A
    /// request over the size limit receives a rejection; a stream that fails before its frame
    /// receives no response.
    pub(crate) async fn serve(self: &Arc<Self>, from: &Principal, stream: net::BiStream) {
        let (mut answers, mut requests) = framed(stream);
        let answer = match requests.next().await {
            Some(Ok(request)) => match decode::<Request>(&request) {
                Ok(Request::Subscribe(asked)) => {
                    return self.stream(from, asked, answers, requests).await;
                }
                request => self.answer(from, request).await,
            },
            Some(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
                let refused = Failure::Rejected(format!("request refused: {error}"));
                encode(&Err::<(), _>(refused))
            }
            unread => {
                tracing::debug!(%from, ?unread, "failed to read log request");
                return;
            }
        };
        if let Err(error) = answers.send(answer.as_slice()).await {
            tracing::debug!(%from, error = %error, "failed to send log response");
        }
    }

    /// Returns the response to `request`, sent by `from`, the `log` of a host or the operator.
    pub(crate) async fn handle(&self, from: &Principal, request: &[u8]) -> Vec<u8> {
        self.answer(from, decode::<Request>(request)).await
    }

    /// Returns the response to the decoded `request`, sent by `from`.
    async fn answer(&self, from: &Principal, request: io::Result<Request>) -> Vec<u8> {
        match request {
            Err(error) => {
                let refused = Failure::Rejected(format!("malformed request: {error}"));
                encode(&Err::<(), _>(refused))
            }
            Ok(Request::Subscribe(_)) => {
                let refused = Failure::Rejected(String::from("a subscription is its own stream"));
                encode(&Err::<(), _>(refused))
            }
            Ok(Request::Raft { to, rpc }) => self.rpc(from, &to, *rpc).await,
            Ok(Request::Identify) => {
                let identified = match self.store_host(from) {
                    Ok(()) => self.logged().await.map(|logged| Identity {
                        store: self.member.store,
                        logged,
                    }),
                    Err(refused) => Err(refused),
                };
                encode(&identified)
            }
            Ok(Request::Append { author, puts }) if vouches(from, &author) => {
                self.operate(&author, puts, true).await
            }
            Ok(Request::Append { author, .. }) => {
                let refused =
                    Failure::Rejected(format!("permission denied: {from} cannot act as {author}"));
                encode(&Err::<(), _>(refused))
            }
            Ok(Request::Forward { author, puts }) => match self.store_host(from) {
                Ok(()) => self.operate(&author, puts, false).await,
                Err(refused) => encode(&Err::<(), _>(refused)),
            },
        }
    }

    /// Returns `Ok` if `from` is on a `log` host: a configured member, or the host of a store
    /// known to Raft.
    ///
    /// # Errors
    ///
    /// [`Failure::Unavailable`] while this store has no configured members, since `from` may
    /// still be on one; [`Failure::Rejected`] if neither the configured members nor the members
    /// known to Raft include it.
    fn store_host(&self, from: &Principal) -> Result<(), Failure> {
        let Some(host) = from.placement().map(|placement| placement.host.as_str()) else {
            return Err(Failure::Rejected(format!("{from} is no store host")));
        };
        let held = self
            .raft
            .voter_ids()
            .chain(self.raft.learner_ids())
            .any(|member| member.host == host);
        let configuration = self.configuration.borrow();
        if held || configuration.members.iter().any(|member| member == host) {
            return Ok(());
        }
        if configuration.members.is_empty() {
            let reason = format!("store of `{}` is not configured", self.member.host);
            return Err(Failure::Unavailable(reason));
        }
        Err(Failure::Rejected(format!("`{host}` is not a store host")))
    }

    /// Returns the response to a Raft RPC addressed to the store `to` from the `log` host of
    /// `from`.
    async fn rpc(&self, from: &Principal, to: &Member, rpc: Rpc) -> Vec<u8> {
        if let Err(refused) = self.store_host(from) {
            return encode(&Err::<(), _>(refused));
        }
        if *to != self.member {
            let refused = Failure::Rejected(format!("store {} is not {to}", self.member));
            return encode(&Err::<(), _>(refused));
        }
        let failed = |error: RaftError<_>| Failure::store(&error);
        match rpc {
            Rpc::Append(request) => {
                let appended = self.raft.append_entries(request).await;
                encode(&appended.map(AppendReply::from).map_err(failed))
            }
            Rpc::Vote(request) => encode(&self.raft.vote(request).await.map_err(failed)),
            Rpc::PreVote(request) => encode(&self.raft.pre_vote(request).await.map_err(failed)),
            Rpc::Chunk {
                transfer,
                offset,
                bytes,
            } => {
                let machine = self.machine.clone();
                let received = blocking(move || machine.receive(transfer, offset, &bytes)).await;
                encode(&received.map_err(Failure::from))
            }
            Rpc::Snapshot {
                vote,
                meta,
                transfer,
                length,
            } => encode(&self.install(vote, meta, transfer, length).await),
        }
    }

    /// Installs the snapshot received as `transfer`, of `length` bytes, which covers `meta`.
    async fn install(
        &self,
        vote: Vote,
        meta: SnapshotMeta,
        transfer: u128,
        length: u64,
    ) -> Result<SnapshotResponse<Types>, Failure> {
        let machine = self.machine.clone();
        let file = blocking(move || machine.received(transfer, length)).await?;
        let snapshot = Snapshot {
            meta,
            snapshot: file,
        };
        let installed = self.raft.install_full_snapshot(vote, snapshot).await;
        let machine = self.machine.clone();
        blocking(move || machine.discard(transfer)).await?;
        installed.map_err(|error| Failure::store(&error))
    }

    /// Returns the response to the append of `puts` requested by `author`: performed as the
    /// leader, or, if `forward` is set and another store is the leader, the leader's response.
    ///
    /// A store that knows no leader first waits up to [`DEADLINE`] for one, because a store
    /// configured a moment ago has not yet elected one, and a store not yet configured may be
    /// about to be.
    async fn operate(&self, author: &Principal, puts: Vec<Put>, forward: bool) -> Vec<u8> {
        let leader = self.leader().await;
        if forward
            && let Some(leader) = leader
            && leader != self.member
        {
            return self.forward(&leader.host, author, puts).await;
        }
        encode(&self.append(author, puts).await)
    }

    /// Appends `puts` with `author` as their author, stamped with this leader's time, and returns
    /// the offset of the first, or the conflict of the first put whose condition does not hold.
    async fn append(
        &self,
        author: &Principal,
        puts: Vec<Put>,
    ) -> Result<Result<Offset, Conflict>, Failure> {
        for put in &puts {
            self.granted(author, &put.topic, Mode::Write)?;
            let (key, value) = (put.key.len(), put.value.as_ref().map_or(0, Vec::len));
            if key > MAX_KEY {
                let reason = format!("key of {key} bytes exceeds {MAX_KEY}");
                return Err(Failure::Rejected(reason));
            }
            if value > MAX_VALUE {
                let reason = format!("value of {value} bytes exceeds {MAX_VALUE}");
                return Err(Failure::Rejected(reason));
            }
            self.writes(author, put)?;
        }
        let command = Command::Append {
            author: author.clone(),
            time: self.now(),
            puts,
        };
        let size = encode(&command).len();
        if size > MAX_BATCH {
            let reason = format!("batch of {size} bytes exceeds {MAX_BATCH}");
            return Err(Failure::Rejected(reason));
        }
        match self.propose(command).await? {
            Outcome::Appended(offsets) => Ok(Ok(offsets.start)),
            Outcome::Conflict(conflict) => Ok(Err(conflict)),
            Outcome::Applied => Err(Failure::Store(String::from(
                "append was applied as another entry",
            ))),
        }
    }

    /// Sends the append of `puts` requested by `author` to the leader on `leader`, and returns
    /// its response.
    async fn forward(&self, leader: &str, author: &Principal, puts: Vec<Put>) -> Vec<u8> {
        let request = Request::Forward {
            author: author.clone(),
            puts,
        };
        match self.hosts.send(leader, &encode(&request)).await {
            Ok(answer) => answer,
            Err(error) => {
                let reason = format!("failed to reach the leader on `{leader}`: {error}");
                encode(&Err::<(), _>(Failure::Unavailable(reason)))
            }
        }
    }

    /// Returns this host's `log`, the author of the events the log itself appends.
    fn own(&self) -> Result<Principal, Failure> {
        let host = self.member.host.parse::<Name>();
        let host = host.map_err(|error| Failure::store(&error))?;
        let component = Name::from_static(LOG);
        Ok(Principal::Component(Placement { component, host }))
    }

    /// Returns the failure for an operation that requires this store to be the leader when it is
    /// not.
    fn not_leading(&self) -> Failure {
        Failure::Leaderless(format!("`{}` does not lead", self.member.host))
    }

    /// Returns the leader this store knows, once it knows one, or `None` if [`DEADLINE`] passes
    /// without one.
    ///
    /// The store counts as the leader only once it accepts writes. The store that initialises
    /// the log has a committed vote for itself before any election, and a newly elected leader
    /// accepts no writes until a quorum acknowledges it.
    async fn leader(&self) -> Option<Member> {
        let wait = self.raft.wait(Some(DEADLINE));
        let metrics = wait.metrics(|metrics| leader(metrics).is_some(), "a leader");
        leader(&metrics.await.ok()?)
    }

    /// Returns [`Failure::PermissionDenied`], with the serial of the declaration checked, unless
    /// the declaration grants `author` access `how` to `topic`. Without a declaration, nothing is
    /// granted.
    fn granted(&self, author: &Principal, topic: &TopicName, how: Mode) -> Result<(), Failure> {
        let declaration = self.hosts.declaration();
        if let Some(declaration) = &declaration
            && declaration.grants(author, topic, how)
        {
            return Ok(());
        }
        Err(Failure::PermissionDenied {
            author: author.clone(),
            topic: topic.clone(),
            how,
            serial: declaration.map(|declaration| declaration.serial),
        })
    }

    /// Returns [`Failure::KeyDenied`], with the serial of the declaration checked, unless the
    /// declaration allows `author` to write `put`, both its key and its value as the key's event.
    /// Without a declaration, no author may write.
    fn writes(&self, author: &Principal, put: &Put) -> Result<(), Failure> {
        let declaration = self.hosts.declaration();
        if let Some(declaration) = &declaration
            && declaration.writes(author, put)
        {
            return Ok(());
        }
        Err(Failure::KeyDenied {
            author: author.clone(),
            topic: put.topic.clone(),
            key: put.key.clone(),
            serial: declaration.map(|declaration| declaration.serial),
        })
    }
}

/// Returns whether a request from `from` may act as `author`: a component may act as any
/// component on its own host, and the operator as the operator.
fn vouches(from: &Principal, author: &Principal) -> bool {
    match (from, author) {
        (Principal::Component(from), Principal::Component(author)) => from.host == author.host,
        (Principal::Operator, Principal::Operator) => true,
        _ => false,
    }
}

/// Returns the output of `future`, or [`Failure::Unavailable`] if it takes longer than
/// [`DEADLINE`].
async fn within<T>(future: impl Future<Output = T>) -> Result<T, Failure> {
    tokio::time::timeout(DEADLINE, future)
        .await
        .map_err(|_| Failure::Unavailable(format!("no quorum answered within {DEADLINE:?}")))
}

/// The log's members as known to its leader, and the store each declared host responded with.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Members {
    /// The stores counted for a majority.
    voters: BTreeSet<Member>,
    /// The stores that replicate but are not counted.
    learners: BTreeSet<Member>,
    /// The learners whose replication lag exceeds Raft's threshold.
    lagging: BTreeSet<Member>,
    /// Whether two configurations are in effect, from an interrupted change.
    joint: bool,
    /// Each declared `log` host, with the store it responded with and whether that store has a
    /// log; `None` if it did not respond.
    declared: BTreeMap<String, Option<(Member, bool)>>,
}

/// The next change of the log's members.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Change {
    /// Initialises a new log of the stores.
    Begin(BTreeSet<Member>),
    /// Adds the store as a learner.
    Learn(Member),
    /// Waits for the learner to catch up.
    Await(Member),
    /// Sets the stores as the voters.
    Vote(BTreeSet<Member>),
    /// Removes the learners.
    Remove(BTreeSet<Member>),
}

/// Returns the next change that moves the members `held` toward the stores of the declared hosts,
/// as decided by the store `member`, where `leads` is whether it is the leader and `logged` is
/// whether it has a log. Returns `None` if there is nothing to change, or if the change is not
/// this store's to make.
///
/// The first declared host initialises a log of every declared host's store once each responds
/// and none has a log. The leader changes the voters to the store each declared host responded
/// with; for a host that does not respond, the log keeps that host's existing stores. The leader
/// adds each such store as a learner and waits for it to catch up, then sets the stores as the
/// voters if the voters differ or the membership is joint, then removes the learners that are not
/// among them.
fn next(member: &Member, logged: bool, leads: bool, held: &Members) -> Option<Change> {
    let first = held.declared.keys().next()?;
    if !logged {
        if *first != member.host {
            return None;
        }
        let stores: Option<BTreeSet<Member>> = (held.declared.values())
            .map(|answer| {
                answer
                    .clone()
                    .filter(|(_, holds)| !holds)
                    .map(|(store, _)| store)
            })
            .collect();
        return stores.map(Change::Begin);
    }
    if !leads {
        return None;
    }
    let target: BTreeSet<Member> = (held.declared.iter())
        .flat_map(|(host, answer)| {
            let kept = (held.voters.iter().chain(&held.learners))
                .filter(move |store| answer.is_none() && store.host == *host);
            answer.iter().map(|(store, _)| store).chain(kept)
        })
        .cloned()
        .collect();
    let unready = target.difference(&held.voters).find_map(|store| {
        if !held.learners.contains(store) {
            Some(Change::Learn(store.clone()))
        } else if held.lagging.contains(store) {
            Some(Change::Await(store.clone()))
        } else {
            None
        }
    });
    if unready.is_some() {
        return unready;
    }
    if held.voters != target || held.joint {
        return Some(Change::Vote(target));
    }
    let strays: BTreeSet<Member> = held.learners.difference(&target).cloned().collect();
    (!strays.is_empty()).then_some(Change::Remove(strays))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the store of `host` with id `id`.
    fn store(host: &str, id: u128) -> Member {
        Member {
            host: host.to_owned(),
            store: id,
        }
    }

    #[test]
    fn a_component_vouches_only_for_its_own_host() {
        let on = |component: &'static str, host: &'static str| {
            Principal::Component(Placement {
                component: Name::from_static(component),
                host: Name::from_static(host),
            })
        };
        let site = on("site", "cloud");
        for (from, author, vouched) in [
            (&site, on("site", "cloud"), true),
            (&site, on(LOG, "cloud"), true),
            (&site, on("site", "guest"), false),
            (&site, Principal::Operator, false),
            (&Principal::Operator, Principal::Operator, true),
            (&Principal::Operator, site.clone(), false),
        ] {
            assert_eq!(vouches(from, &author), vouched, "{from} as {author}");
        }
    }

    #[test]
    fn the_first_member_begins_a_log_once_every_member_answers_and_none_holds_one() {
        let fresh = Members {
            voters: BTreeSet::new(),
            learners: BTreeSet::new(),
            lagging: BTreeSet::new(),
            joint: false,
            declared: BTreeMap::from([
                ("cloud".to_owned(), Some((store("cloud", 1), false))),
                ("guest".to_owned(), Some((store("guest", 2), false))),
            ]),
        };
        let held = Members {
            declared: BTreeMap::from([
                ("cloud".to_owned(), Some((store("cloud", 1), false))),
                ("guest".to_owned(), Some((store("guest", 2), true))),
            ]),
            ..fresh.clone()
        };
        let begun = Change::Begin(BTreeSet::from([store("cloud", 1), store("guest", 2)]));
        assert_eq!(
            [
                next(&store("cloud", 1), false, false, &fresh),
                next(&store("guest", 2), false, false, &fresh),
                next(&store("cloud", 1), false, false, &held),
            ],
            [Some(begun), None, None]
        );
    }

    #[test]
    fn a_log_is_not_begun_while_a_member_does_not_answer() {
        let held = Members {
            voters: BTreeSet::new(),
            learners: BTreeSet::new(),
            lagging: BTreeSet::new(),
            joint: false,
            declared: BTreeMap::from([
                ("cloud".to_owned(), Some((store("cloud", 1), false))),
                ("guest".to_owned(), None),
            ]),
        };
        assert_eq!(next(&store("cloud", 1), false, false, &held), None);
    }

    #[test]
    fn only_the_leader_changes_the_members() {
        let held = Members {
            voters: BTreeSet::from([store("cloud", 1)]),
            learners: BTreeSet::new(),
            lagging: BTreeSet::new(),
            joint: false,
            declared: BTreeMap::from([
                ("cloud".to_owned(), Some((store("cloud", 1), true))),
                ("guest".to_owned(), Some((store("guest", 2), false))),
            ]),
        };
        let undeclared = Members {
            declared: BTreeMap::new(),
            ..held.clone()
        };
        assert_eq!(
            [
                next(&store("cloud", 1), true, false, &held),
                next(&store("cloud", 1), true, true, &undeclared),
                next(&store("cloud", 1), true, true, &held),
            ],
            [None, None, Some(Change::Learn(store("guest", 2)))]
        );
    }

    #[test]
    fn a_declared_store_is_added_as_a_learner_then_awaited_then_made_a_voter() {
        let unknown = Members {
            voters: BTreeSet::from([store("cloud", 1)]),
            learners: BTreeSet::new(),
            lagging: BTreeSet::new(),
            joint: false,
            declared: BTreeMap::from([
                ("cloud".to_owned(), Some((store("cloud", 1), true))),
                ("guest".to_owned(), Some((store("guest", 2), false))),
            ]),
        };
        let lagging = Members {
            learners: BTreeSet::from([store("guest", 2)]),
            lagging: BTreeSet::from([store("guest", 2)]),
            ..unknown.clone()
        };
        let caught_up = Members {
            lagging: BTreeSet::new(),
            ..lagging.clone()
        };
        assert_eq!(
            [&unknown, &lagging, &caught_up].map(|held| next(&store("cloud", 1), true, true, held)),
            [
                Some(Change::Learn(store("guest", 2))),
                Some(Change::Await(store("guest", 2))),
                Some(Change::Vote(BTreeSet::from([
                    store("cloud", 1),
                    store("guest", 2)
                ]))),
            ]
        );
    }

    #[test]
    fn a_host_that_does_not_answer_keeps_its_stores() {
        let held = Members {
            voters: BTreeSet::from([store("cloud", 1), store("guest", 2)]),
            learners: BTreeSet::from([store("laptop", 3)]),
            lagging: BTreeSet::new(),
            joint: false,
            declared: BTreeMap::from([
                ("cloud".to_owned(), Some((store("cloud", 1), true))),
                ("guest".to_owned(), None),
                ("laptop".to_owned(), Some((store("laptop", 3), true))),
            ]),
        };
        let voters = BTreeSet::from([store("cloud", 1), store("guest", 2), store("laptop", 3)]);
        assert_eq!(
            next(&store("cloud", 1), true, true, &held),
            Some(Change::Vote(voters))
        );
    }

    #[test]
    fn a_store_no_longer_declared_is_removed_after_the_voters_change() {
        let held = Members {
            voters: BTreeSet::from([store("cloud", 1), store("guest", 2)]),
            learners: BTreeSet::from([store("guest", 4), store("laptop", 3)]),
            lagging: BTreeSet::new(),
            joint: false,
            declared: BTreeMap::from([
                ("cloud".to_owned(), Some((store("cloud", 1), true))),
                ("guest".to_owned(), Some((store("guest", 4), true))),
            ]),
        };
        let voted = Members {
            voters: BTreeSet::from([store("cloud", 1), store("guest", 4)]),
            learners: BTreeSet::from([store("laptop", 3)]),
            ..held.clone()
        };
        assert_eq!(
            [&held, &voted].map(|held| next(&store("cloud", 1), true, true, held)),
            [
                Some(Change::Vote(BTreeSet::from([
                    store("cloud", 1),
                    store("guest", 4)
                ]))),
                Some(Change::Remove(BTreeSet::from([store("laptop", 3)]))),
            ]
        );
    }

    #[test]
    fn a_joint_membership_is_brought_to_the_declared_stores() {
        let held = Members {
            voters: BTreeSet::from([store("cloud", 1), store("guest", 2)]),
            learners: BTreeSet::new(),
            lagging: BTreeSet::new(),
            joint: true,
            declared: BTreeMap::from([
                ("cloud".to_owned(), Some((store("cloud", 1), true))),
                ("guest".to_owned(), Some((store("guest", 2), true))),
            ]),
        };
        let voters = BTreeSet::from([store("cloud", 1), store("guest", 2)]);
        assert_eq!(
            next(&store("cloud", 1), true, true, &held),
            Some(Change::Vote(voters))
        );
    }

    #[test]
    fn members_as_declared_change_nothing() {
        let held = Members {
            voters: BTreeSet::from([store("cloud", 1), store("guest", 2)]),
            learners: BTreeSet::new(),
            lagging: BTreeSet::new(),
            joint: false,
            declared: BTreeMap::from([
                ("cloud".to_owned(), Some((store("cloud", 1), true))),
                ("guest".to_owned(), Some((store("guest", 2), true))),
            ]),
        };
        assert_eq!(next(&store("cloud", 1), true, true, &held), None);
    }
}
