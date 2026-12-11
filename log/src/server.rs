//! [`Server`], the log on a `log` host: a Raft node over the host's store, which answers the
//! log on every host, and serves each subscription it leads ([`subscription`]).

mod subscription;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use fjall::Database;
use futures::{SinkExt as _, StreamExt as _};
use openraft::errors::{ClientWriteError, InitializeError, LinearizableReadError, RaftError};
use openraft::async_runtime::watch::WatchReceiver as _;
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
use crate::event::{Configuration, Offset, Put, Record};
use crate::machine::{MAX_KEY, Machine, blocking};
use crate::network::Network;
use crate::wire::{AppendReply, Hosts, Identity, Operation, Request, Rpc, framed};
use schema::declaration::{Declaration, Use};
use schema::native::LOG;
use schema::{Name, Placement, Principal, Retention, TopicName};

/// The interval of the leader's heartbeats, in milliseconds.
const HEARTBEAT: u64 = 250;

/// The least and most a follower waits for the leader before it stands, in milliseconds.
const ELECTION: (u64, u64) = (1_000, 2_000);

/// The most a request of a snapshot's transfer takes, in milliseconds.
const SNAPSHOT_TRANSFER: u64 = 60_000;

/// How many entries a store applies before it builds a snapshot and purges the entries before it.
const SNAPSHOT_AFTER: u64 = 10_000;

/// The most a store waits for a leader, for a quorum to commit an entry or confirm a read, and
/// a `log` host's `log` for its store to open.
pub(crate) const DEADLINE: Duration = Duration::from_secs(5);

/// The most a store holds a request for the next event before it answers none.
const WAIT: Duration = Duration::from_secs(10);

/// The first and the longest wait before a store brings the log toward its configuration again
/// while a declared host does not answer; it doubles with each attempt.
const MEMBERSHIP: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(10));

/// The least time between two expiries of the events older than their topic's period.
const EXPIRY: Duration = Duration::from_secs(60);

/// How often a store builds a snapshot whatever it applied since: a file under its directory's
/// `snapshots`, written whole and then renamed, which a backup of the host's persistent root
/// copies consistently where it copies the store's database not.
const SNAPSHOT_EVERY: Duration = Duration::from_hours(1);

/// The most bytes of an event's value: each passes whole through a subscriber's memory.
/// Content past it is an object.
const MAX_VALUE: usize = 1 << 20;

/// The most bytes of the encoding of a batch: one entry, synced to a majority.
const MAX_BATCH: usize = 16 << 20;

/// The log on a `log` host.
///
/// It is one node of the log's Raft, whose members are the stores of the `log` hosts. Every
/// request goes to the leader, which proposes each append as one entry and confirms each read
/// with a quorum.
pub(crate) struct Server {
    inner: Arc<Inner>,
    /// The task that brings the log toward its configuration, aborted once the server is
    /// dropped.
    _converging: AbortOnDropHandle<()>,
}

/// What a [`Server`] holds, and its clients reach where they are on its host.
pub(crate) struct Inner {
    member: Member,
    raft: Raft,
    machine: Machine,
    /// The other hosts, and the declaration that lists them and grants each author its topics.
    hosts: Hosts,
    /// The clock a server stamps events by.
    clock: Arc<dyn HostWallClock + Send + Sync>,
    configuration: watch::Sender<Configuration>,
    /// The stores Raft sends to whose last RPC had no answer, as the [`Network`] tells.
    unreached: watch::Sender<BTreeSet<Member>>,
}

impl Server {
    /// Opens the log of `host` in `dir`, created where absent, reaching the other `log` hosts on
    /// `endpoint` at the ids `declaration` lists, admitting each append and read by the author's
    /// grant in it, and stamping events with `clock`'s time, in milliseconds since the Unix
    /// epoch.
    ///
    /// A store created in `dir` takes a new id, of `seed`, the host and the clock's time, so a store
    /// whose directory is lost returns as another member; its Raft node draws its randomness from
    /// `seed` and the store. The server takes part in the log once [`Server::configure`] names its
    /// members.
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

    /// Opens the log of `host` in `dir` with Raft's `config`, as [`Server::open`] does.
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
    /// Where no member's store holds a log, the first member initialises a new log of the members
    /// once each answers with its store's id. The leader brings the members to `members`, a member
    /// that answers with a new id becoming a new node, and brings the topics to what they keep.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] if a member did not answer, is not yet configured, or the leader
    /// could not change the log in time; it tries again. [`Error::Rejected`] if a member's own
    /// configuration excludes this host. [`Error::Store`] if the store failed.
    pub(crate) async fn configure(&self, configuration: Configuration) -> Result<()> {
        self.inner.configuration.send_replace(configuration.clone());
        let converged = self.inner.converge(&configuration).await;
        converged.map(drop).map_err(Error::from)
    }

    /// Stops the server's part in the log: Raft shuts down, and the store closes once the
    /// server and what its clients hold of it are dropped.
    pub(crate) async fn close(&self) {
        if let Err(error) = self.inner.raft.shutdown().await {
            tracing::warn!(host = %self.inner.member.host, error = %error, "Raft did not shut down");
        }
    }

    /// Returns whether this host's store is a voter of the log: a member a majority counts.
    pub(crate) fn votes(&self) -> bool {
        self.inner.votes()
    }

    /// Returns what the server holds, which its host's clients reach it by.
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

/// Returns the configuration of the log's Raft.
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

/// Returns the leader `metrics` name: another store, or this one once it takes writes, a quorum
/// having acknowledged it.
fn leader(metrics: &RaftMetrics<Types>) -> Option<Member> {
    let leader = metrics.current_leader.as_ref()?;
    let leads = metrics.state == ServerState::Leader && metrics.last_quorum_acked.is_some();
    (*leader != metrics.id || leads).then(|| leader.clone())
}

/// Brings the log toward its configuration while the server is open: once, and again whenever
/// the configuration, Raft's state or members, or the stores that answer Raft change; when an
/// event of a period's topic next expires; and, while the members are not settled or the round
/// fails, after a wait of [`MEMBERSHIP`]. Builds a snapshot every [`SNAPSHOT_EVERY`].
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
    let mut attempts = 0;
    loop {
        let Some(held) = inner.upgrade() else {
            return;
        };
        let stated = configuration.borrow_and_update().clone();
        let converged = held.converge(&stated).await.map_err(Error::from);
        if let Err(error) = &converged {
            tracing::warn!(member = %held.member, error = %error, "failed to converge log");
        }
        let due = match converged {
            Ok((true, expiry)) => {
                attempts = 0;
                expiry
            }
            Ok((false, _)) | Err(_) => {
                attempts += 1;
                Some(crate::backoff(MEMBERSHIP.0, MEMBERSHIP.1, attempts))
            }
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

    /// Begins the log where no member holds one, then, where this store leads, brings the
    /// members and what the topics keep to `configuration`, and expires the events older than
    /// their topic's period.
    ///
    /// The round identifies each declared host once, then makes the change [`next`] returns and
    /// reads Raft's members again, until none is to change.
    ///
    /// Returns whether the members are settled, every declared host having answered or the
    /// members being another store's to change, and the time until an event next expires, as
    /// [`retain`](Inner::retain) returns it.
    async fn converge(
        &self,
        configuration: &Configuration,
    ) -> Result<(bool, Option<Duration>), Failure> {
        let identified = configuration.members.iter().map(|host| async move {
            (host.clone(), self.identify(host).await.ok())
        });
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

    /// Returns the members this store's Raft holds, with the store each host of `declared`
    /// answers.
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

    /// Makes `change` to the log's members.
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

    /// Returns whether this store holds a log: it was initialised, or a leader added it.
    async fn logged(&self) -> Result<bool, Failure> {
        let initialized = self.raft.is_initialized().await;
        initialized.map_err(|error| Failure::store(&error))
    }

    /// Returns the store on `host`, by the id it answers, and whether it holds a log.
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

    /// Proposes, where this store leads, what each topic keeps where the log holds otherwise, and
    /// the expiry of each topic of a period that holds older events.
    ///
    /// Returns the time until an event of a period's topic next expires, [`EXPIRY`] at the least:
    /// a period, for a topic that holds no event. `None` where this store does not lead or no
    /// topic keeps a period.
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

    /// Proposes `command` as one entry, and returns its outcome once this store applied it.
    ///
    /// # Errors
    ///
    /// [`Failure::NotLeader`] if this store does not lead; [`Failure::Unavailable`] if the entry
    /// was not committed in time, which it may still be.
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

    /// Returns once a quorum confirms this store leads and it has applied every entry committed
    /// before.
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

    /// Answers the one request `stream` carries, which `from` opened: reads its frame, and
    /// writes the answer, or each page of the subscription it asks for until the stream ends. A
    /// request past the limit is answered refused; a stream that fails before its frame is left
    /// unanswered.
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
                tracing::debug!(%from, ?unread, "log request unread");
                return;
            }
        };
        if let Err(error) = answers.send(answer.as_slice()).await {
            tracing::debug!(%from, error = %error, "log answer unsent");
        }
    }

    /// Answers `request`, which `from` sent: the `log` of a host, or the operator.
    pub(crate) async fn handle(&self, from: &Principal, request: &[u8]) -> Vec<u8> {
        self.answer(from, decode::<Request>(request)).await
    }

    /// Answers `request`, which `from` sent, as it was decoded.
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
            Ok(Request::Log { author, operation }) if from.vouches(&author) => {
                self.operate(&author, operation, true).await
            }
            Ok(Request::Log { author, .. }) => {
                let refused = Failure::Rejected(format!("{from} may not ask as {author}"));
                encode(&Err::<(), _>(refused))
            }
            Ok(Request::Forward { author, operation }) => match self.store_host(from) {
                Ok(()) => self.operate(&author, operation, false).await,
                Err(refused) => encode(&Err::<(), _>(refused)),
            },
        }
    }

    /// Returns whether `from` is a `log` host's: a member configured, or the host of a store Raft
    /// holds.
    ///
    /// # Errors
    ///
    /// [`Failure::Unavailable`] while this store has no members configured, as `from` may yet be
    /// one's; [`Failure::Rejected`] if the members configured and those Raft holds exclude it.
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

    /// Answers a Raft RPC to the store `to` from the `log` host `from` is of.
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

    /// Answers `operation`, which `author` asked: as the leader, or, where `forward` and another
    /// store leads, with the leader's answer.
    ///
    /// A store that knows no leader first waits for one, for at most [`DEADLINE`]: a store
    /// configured a moment before has not yet elected one, and one not yet configured may be.
    async fn operate(&self, author: &Principal, operation: Operation, forward: bool) -> Vec<u8> {
        let leader = self.leader().await;
        if forward
            && let Some(leader) = leader
            && leader != self.member
        {
            return self.forward(&leader.host, author, operation).await;
        }
        match operation {
            Operation::Append(puts) => encode(&self.append(author, puts).await),
            Operation::Keys {
                topic,
                after,
                limit,
            } => {
                let read = move |machine: &Machine, topic: &TopicName| {
                    machine.keys(topic, after.as_deref(), limit)
                };
                encode(&self.read(author, topic, read).await)
            }
            Operation::Range { topic, from, limit } => {
                let read =
                    move |machine: &Machine, topic: &TopicName| machine.range(topic, from, limit);
                encode(&self.read(author, topic, read).await)
            }
            Operation::Next { topic, from } => encode(&self.next(author, topic, from).await),
        }
    }

    /// Appends `puts` as `author`'s, stamped with this leader's time.
    async fn append(&self, author: &Principal, puts: Vec<Put>) -> Result<Range<Offset>, Failure> {
        for put in &puts {
            if !self.granted(author, &put.topic, &[Use::Produce]) {
                return Err(Failure::PermissionDenied {
                    author: author.clone(),
                    topic: put.topic.clone(),
                    how: Use::Produce,
                });
            }
            let (key, value) = (put.key.len(), put.value.as_ref().map_or(0, Vec::len));
            if key > MAX_KEY {
                let reason = format!("key of {key} bytes exceeds {MAX_KEY}");
                return Err(Failure::Rejected(reason));
            }
            if value > MAX_VALUE {
                let reason = format!("value of {value} bytes exceeds {MAX_VALUE}");
                return Err(Failure::Rejected(reason));
            }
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
            Outcome::Appended(offsets) => Ok(offsets),
            Outcome::Conflict { index, newest } => Err(Failure::Conflict { index, newest }),
            Outcome::Applied => Err(Failure::Store(String::from(
                "append was applied as another entry",
            ))),
        }
    }

    /// Returns what `read` reads of `topic` once the read is linearizable, where `author` reads
    /// it.
    async fn read<T: Send + 'static>(
        &self,
        author: &Principal,
        topic: TopicName,
        read: impl FnOnce(&Machine, &TopicName) -> io::Result<T> + Send + 'static,
    ) -> Result<T, Failure> {
        self.reads(author, &topic)?;
        self.linearize().await?;
        let machine = self.machine.clone();
        Ok(blocking(move || read(&machine, &topic)).await?)
    }

    /// Returns the first event of `topic` at or after `from`, waiting for it for at most
    /// [`WAIT`], where `author` reads it.
    async fn next(
        &self,
        author: &Principal,
        topic: TopicName,
        from: Offset,
    ) -> Result<Option<Record>, Failure> {
        self.reads(author, &topic)?;
        self.linearize().await?;
        let deadline = tokio::time::Instant::now() + WAIT;
        let mut end = self.machine.end();
        loop {
            end.mark_unchanged();
            let (machine, topic) = (self.machine.clone(), topic.clone());
            let found = blocking(move || machine.range(&topic, from, 1)).await?;
            if let Some(event) = found.into_iter().next() {
                return Ok(Some(event));
            }
            match tokio::time::timeout_at(deadline, end.changed()).await {
                Err(_) => return Ok(None),
                Ok(Err(_)) => return Err(Failure::Unavailable(String::from("store closed"))),
                Ok(Ok(())) => {}
            }
        }
    }

    /// Sends `operation`, which `author` asked, to the leader on `leader`, and returns its answer.
    async fn forward(&self, leader: &str, author: &Principal, operation: Operation) -> Vec<u8> {
        let request = Request::Forward {
            author: author.clone(),
            operation,
        };
        match self.hosts.send(leader, &encode(&request)).await {
            Ok(answer) => answer,
            Err(error) => {
                let reason = format!("failed to reach the leader on `{leader}`: {error}");
                encode(&Err::<(), _>(Failure::Unavailable(reason)))
            }
        }
    }

    /// Returns this host's `log`, whom the events the log itself appends are of.
    fn own(&self) -> Result<Principal, Failure> {
        let host = self.member.host.parse::<Name>();
        let host = host.map_err(|error| Failure::store(&error))?;
        let component = Name::from_static(LOG);
        Ok(Principal::Component(Placement { component, host }))
    }

    /// Returns the failure of an operation this store was to lead and does not.
    fn not_leading(&self) -> Failure {
        Failure::Leaderless(format!("`{}` does not lead", self.member.host))
    }

    /// Returns whether this host's store is a voter of the log.
    pub(crate) fn votes(&self) -> bool {
        self.raft.voter_ids().any(|voter| voter == self.member)
    }

    /// Returns the leader this store knows once it knows one, or `None` once [`DEADLINE`] has
    /// passed without one.
    ///
    /// The store is the leader only once it takes writes: the store that initialises the log
    /// holds a committed vote for itself before any election, and a leader newly elected takes
    /// none until a quorum acknowledges it.
    async fn leader(&self) -> Option<Member> {
        let wait = self.raft.wait(Some(DEADLINE));
        let metrics = wait.metrics(|metrics| leader(metrics).is_some(), "a leader");
        leader(&metrics.await.ok()?)
    }

    /// Returns whether the declaration grants `author` `topic` in one of the ways `uses` names;
    /// `false` without a declaration.
    fn granted(&self, author: &Principal, topic: &TopicName, uses: &[Use]) -> bool {
        self.hosts.declaration().is_some_and(|declaration| {
            uses.iter()
                .any(|&how| declaration.grants(author, topic, how))
        })
    }

    /// Returns whether `author` reads `topic`: uses it at all, as an append reads what it is
    /// conditional on, and each use is held to its grant where the author's import is linked.
    fn reads(&self, author: &Principal, topic: &TopicName) -> Result<(), Failure> {
        if self.granted(author, topic, &[Use::Read, Use::Watch, Use::Produce]) {
            return Ok(());
        }
        Err(Failure::PermissionDenied {
            author: author.clone(),
            topic: topic.clone(),
            how: Use::Read,
        })
    }
}

/// Returns what `future` returns, or [`Failure::Unavailable`] where it takes longer than
/// [`DEADLINE`].
async fn within<T>(future: impl Future<Output = T>) -> Result<T, Failure> {
    tokio::time::timeout(DEADLINE, future)
        .await
        .map_err(|_| Failure::Unavailable(format!("no quorum answered within {DEADLINE:?}")))
}

/// The log's members as its leader holds them, and the store each declared host answers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Members {
    /// The stores a majority counts.
    voters: BTreeSet<Member>,
    /// The stores that replicate and are not counted.
    learners: BTreeSet<Member>,
    /// The learners whose replication lags past Raft's threshold.
    lagging: BTreeSet<Member>,
    /// Whether two configurations are in effect, of a change cut short.
    joint: bool,
    /// Each declared `log` host, with the store it answers and whether that store holds a log;
    /// `None` where it does not answer.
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
    /// Makes the stores the voters.
    Vote(BTreeSet<Member>),
    /// Removes the learners.
    Remove(BTreeSet<Member>),
}

/// Returns the next change that brings the members `held` to the stores of its declared hosts,
/// as the store `member` decides it: `leads` where it leads, `logged` where it holds a log.
/// `None` where nothing is to change, or the change is not this store's to make.
///
/// The first declared host begins a log of every declared host's store once each answers and
/// none holds a log. The leader brings the voters to the store each declared host answers, a
/// host that does not answer keeping the stores the log holds of it: it adds each such store as
/// a learner and waits for it to catch up, then makes the stores the voters where the voters
/// differ or the membership is joint, then removes the learners outside them.
fn next(member: &Member, logged: bool, leads: bool, held: &Members) -> Option<Change> {
    let first = held.declared.keys().next()?;
    if !logged {
        if *first != member.host {
            return None;
        }
        let stores: Option<BTreeSet<Member>> = (held.declared.values())
            .map(|answer| answer.clone().filter(|(_, holds)| !holds).map(|(store, _)| store))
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

    /// Returns the store of `host` whose id is `id`.
    fn store(host: &str, id: u128) -> Member {
        Member {
            host: host.to_owned(),
            store: id,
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
