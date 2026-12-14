//! [`Member`]: an instance whose host the declaration makes a member, a voter or a learner of the
//! Raft group, and what it does: serve the operations, begin the group, and, while it leads, keep
//! the group's membership equal to the declaration's and apply the topics' retention.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::BackoffBuilder as _;
use futures::StreamExt as _;
use openraft::ChangeMembers;
use openraft::ReadPolicy;
use openraft::type_config::async_runtime::watch::WatchReceiver as _;
use parking_lot::Mutex;
use schema::database::{Hash, Item, Offset, Put, Record, Start};
use schema::declaration::Declaration;
use schema::kernel::{Ended, State};
use schema::{Name, Placement, Principal, TopicName, native};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::bodies::{Bodies, Place, Staged};
use crate::client::{Contents, Items, WAITS};
use crate::error::{Error, Result};
use crate::peer::{self, Appended, Hello, Submission, function};
use crate::raft::Raft;
use crate::store::{Applied, Command, Held, Store};
use crate::{Kernel, Shared, admit};

use crate::network::Network;

/// The longest an append waits for a leader to append it.
const APPEND: Duration = Duration::from_secs(10);

/// How often the first voter asks the voters whether the group can begin.
const BEGIN: Duration = Duration::from_secs(2);

/// The longest a member waits for another to say which node it has.
const HELLO: Duration = Duration::from_secs(5);

/// How often the leader brings the membership in line with the declaration.
const RECONCILE: Duration = Duration::from_secs(5);

/// How often the leader applies the topics' retention.
const RETAIN: Duration = Duration::from_secs(60);

/// How often a member deletes the bodies no longer held, and builds a snapshot.
const HOURLY: Duration = Duration::from_secs(60 * 60);

/// The most entries a learner may be behind the leader to become a voter.
const CAUGHT_UP: u64 = 100;

/// Starts and stops the member of the instance `shared` as the declarations it applies make its
/// host one or not. Returns once the instance is dropped.
pub(crate) async fn supervise(shared: Weak<Shared>) {
    let Some(mut declarations) = shared
        .upgrade()
        .map(|shared| shared.declaration.subscribe())
    else {
        return;
    };
    let mut store: Option<Arc<Store>> = None;
    let mut waits = WAITS.build();
    loop {
        let declaration = declarations.borrow_and_update().clone();
        let Some(instance) = shared.upgrade() else {
            return;
        };
        let wanted = declaration
            .as_deref()
            .is_some_and(|declaration| member(declaration, instance.host.as_ref()));
        let mut retry = None;
        match (wanted, instance.member()) {
            (true, None) => match Member::start(&instance, &mut store).await {
                Ok(member) => {
                    instance.member.send_replace(Some(member));
                    waits = WAITS.build();
                }
                Err(error) => {
                    tracing::warn!("failed to start the database's member: {error}");
                    let report = schema::Report::new(&error).to_string();
                    instance
                        .state
                        .send_replace(State::Restarting(Ended::State(report)));
                    retry = waits.next();
                }
            },
            (false, Some(member)) => {
                instance.member.send_replace(None);
                member.shutdown().await;
                instance.state.send_replace(State::Running);
            }
            _ => {}
        }
        drop(instance);
        let retried = async {
            match retry {
                Some(wait) => tokio::time::sleep(wait).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            changed = declarations.changed() => if changed.is_err() {
                return;
            },
            () = retried => {}
        }
    }
}

/// Returns whether `declaration` makes `host` a member: a voter or a learner.
fn member(declaration: &Declaration, host: Option<&Name>) -> bool {
    host.is_some_and(|host| {
        declaration.databases.contains(host) || declaration.replicas.contains(host)
    })
}

/// An instance's member of the group.
pub(crate) struct Member {
    host: Name,
    kernel: Arc<dyn Kernel>,
    declarations: watch::Receiver<Option<Arc<Declaration>>>,
    pub(crate) raft: Raft,
    pub(crate) store: Arc<Store>,
    pub(crate) node: u64,
    bodies: Bodies,
    /// The node each member's host answered it has.
    known: Mutex<BTreeMap<Name, u64>>,
    tasks: Mutex<Vec<AbortOnDropHandle<()>>>,
    /// Cancelled when the member stops, which ends the subscriptions it serves.
    stopped: CancellationToken,
}

impl std::fmt::Debug for Member {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Member")
            .field("host", &self.host)
            .field("node", &self.node)
            .finish_non_exhaustive()
    }
}

impl Member {
    /// Starts the member of the instance `shared`, over `store`, which it opens if it is `None`.
    ///
    /// # Errors
    ///
    /// Returns the store's failure to open, and Raft's to start.
    async fn start(shared: &Arc<Shared>, store: &mut Option<Arc<Store>>) -> Result<Arc<Member>> {
        let host = shared
            .host
            .clone()
            .expect("only a host's instance is a member");
        let store = match store {
            Some(store) => Arc::clone(store),
            None => {
                let directory = shared.directory.join("store");
                crate::blocking(|| std::fs::create_dir_all(&directory)).map_err(Error::Store)?;
                let node = node(shared.seed, &host, shared.kernel.now());
                let opened = Arc::new(Store::open(&directory, node)?);
                *store = Some(Arc::clone(&opened));
                opened
            }
        };
        let node = store.node()?;
        clear(&shared.directory)?;
        let (named, fetched) = mpsc::unbounded_channel();
        let network = Network {
            kernel: Arc::clone(&shared.kernel),
        };
        let seed = shared.seed ^ node;
        let directory = shared.directory.clone();
        let raft =
            crate::raft::start(node, Arc::clone(&store), directory, network, named, seed).await;
        let raft = raft.map_err(|error| Error::unavailable(error.to_string()))?;
        let member = Arc::new(Member {
            bodies: Bodies::new(
                host.clone(),
                Arc::clone(&shared.disk),
                Arc::clone(&shared.kernel),
            ),
            host,
            kernel: Arc::clone(&shared.kernel),
            declarations: shared.declaration.subscribe(),
            raft,
            store,
            node,
            known: Mutex::new(BTreeMap::new()),
            tasks: Mutex::new(Vec::new()),
            stopped: CancellationToken::new(),
        });
        let weak = Arc::downgrade(&member);
        let tasks = [
            tokio::spawn(begin(weak.clone())),
            tokio::spawn(lead(weak.clone())),
            tokio::spawn(fetch(weak.clone(), fetched)),
            tokio::spawn(hourly(weak.clone())),
            tokio::spawn(report(weak, Arc::downgrade(shared))),
        ];
        *member.tasks.lock() = tasks.into_iter().map(AbortOnDropHandle::new).collect();
        Ok(member)
    }

    /// Stops the member: its tasks, the subscriptions it serves, and its Raft node.
    pub(crate) async fn shutdown(&self) {
        self.stopped.cancel();
        drop(std::mem::take(&mut *self.tasks.lock()));
        if let Err(error) = self.raft.shutdown().await {
            tracing::warn!("failed to shut the database's Raft node down: {error}");
        }
    }

    /// Returns the declaration the member applies.
    fn declaration(&self) -> Result<Arc<Declaration>> {
        let declaration = self.declarations.borrow().clone();
        declaration.ok_or_else(|| Error::unavailable("no declaration"))
    }

    /// Returns where the declaration keeps bodies.
    fn place(&self) -> Result<(Arc<Declaration>, Place)> {
        let declaration = self.declaration()?;
        let place = self.bodies.place(&declaration)?;
        Ok((declaration, place))
    }

    /// Returns whether this node leads the group.
    async fn leads(&self) -> bool {
        self.raft.current_leader().await == Some(self.node)
    }

    /// Returns the host of the node `node`, as the group's membership names it.
    fn host_of(&self, node: u64) -> Option<Name> {
        let metrics = self.raft.metrics().borrow_watched().clone();
        metrics.membership_config.get_node(&node).cloned()
    }

    /// Returns the other members' hosts, as the declaration lists them.
    fn others(&self) -> Result<Vec<Name>> {
        let declaration = self.declaration()?;
        let members = declaration.databases.iter().chain(&declaration.replicas);
        Ok(members
            .filter(|member| **member != self.host)
            .cloned()
            .collect())
    }

    // The operations.

    /// Appends `batch` by `author`: stores its bodies, then has the leader append it.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`admit::append`], the bodies' own errors, and
    /// [`Error::Unavailable`] where no leader answered in time.
    pub(crate) async fn append(
        &self,
        author: Principal,
        batch: Vec<Put<Contents>>,
    ) -> Result<Appended> {
        let (declaration, place) = self.place()?;
        admit::append(&declaration, &author, &batch)?;
        let mut staged: Vec<Option<Staged>> = Vec::with_capacity(batch.len());
        let mut puts = Vec::with_capacity(batch.len());
        for put in batch {
            let mut contents = None;
            puts.push(put.map_body(|body| contents = Some(body)));
            staged.push(match contents {
                Some(contents) => Some(self.bodies.stage(&place, contents).await?),
                None => None,
            });
        }
        let hashes: Vec<Hash> = staged
            .iter()
            .flatten()
            .map(|staged| staged.body.hash)
            .collect();
        let mut generations = Vec::new();
        if !hashes.is_empty() {
            let held = self
                .submit(Submission::Hold { hashes }, Some(declaration.serial))
                .await?;
            let Applied::Held(held) = held else {
                return Err(Error::Invalid("a hold answered another command".into()));
            };
            generations = held;
        }
        let mut generations = generations.into_iter();
        let mut batch = Vec::with_capacity(puts.len());
        for (put, staged) in puts.into_iter().zip(staged) {
            let held = match staged {
                Some(staged) => {
                    let generation = generations
                        .next()
                        .expect("a hold answers a generation for each body");
                    self.bodies.promote(&place, &staged, generation).await?;
                    if !place.shared {
                        self.spread(&declaration, &place, staged.body.hash, generation)
                            .await?;
                    }
                    Some(Held {
                        body: staged.body,
                        generation,
                    })
                }
                None => None,
            };
            batch.push(put.map_body(|()| held.expect("a put with a body was staged")));
        }
        let submission = Submission::Append { author, batch };
        peer::appended(self.submit(submission, Some(declaration.serial)).await?)
    }

    /// Has the leader append `submission`, and returns its answer, as the instance holding the
    /// declaration of `serial` returns it.
    ///
    /// # Errors
    ///
    /// Returns the leader's refusal, and [`Error::Unavailable`] where no leader answered in time.
    async fn submit(&self, submission: Submission, serial: Option<u64>) -> Result<Applied> {
        let deadline = tokio::time::Instant::now() + APPEND;
        let mut waits = WAITS.build();
        loop {
            match self.raft.current_leader().await {
                Some(leader) if leader == self.node => return self.lead(submission).await,
                Some(leader) if let Some(host) = self.host_of(leader) => {
                    let message = peer::message(&submission, Vec::new());
                    let response = self.kernel.request(&host, function::SUBMIT, message);
                    let response = tokio::time::timeout_at(deadline, response).await;
                    let response = response
                        .unwrap_or_else(|elapsed| Err(schema::Error::Retry(elapsed.to_string())));
                    return Ok(peer::answer::<Applied>(response, serial)?.0);
                }
                _ => {}
            }
            let wait = waits.next().expect("the waits are without end");
            if tokio::time::Instant::now() + wait > deadline {
                return Err(Error::unavailable("no leader answered"));
            }
            tokio::time::sleep(wait).await;
        }
    }

    /// As the leader, admits `submission` by the declaration and appends it.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`admit::append`], and [`Error::Unavailable`] where this node does
    /// not lead or the entry is not applied in time.
    pub(crate) async fn lead(&self, submission: Submission) -> Result<Applied> {
        let declaration = self.declaration()?;
        let time = millis(self.kernel.now());
        let command = match submission {
            Submission::Append { author, batch } => {
                admit::append(&declaration, &author, &batch)?;
                Command::Append {
                    author,
                    time,
                    batch,
                }
            }
            Submission::Hold { hashes } => Command::Hold { time, hashes },
        };
        let written = tokio::time::timeout(APPEND, self.raft.client_write(command)).await;
        match written {
            Ok(Ok(response)) => Ok(response.data),
            Ok(Err(error)) => Err(Error::unavailable(error.to_string())),
            Err(elapsed) => Err(Error::unavailable(elapsed)),
        }
    }

    /// Returns once this member has applied every entry the leader had committed when it was
    /// called, waiting for a leader.
    async fn linearize(&self) {
        let mut waits = WAITS.build();
        loop {
            match self.read_index().await {
                Ok(index) => {
                    let wait = self.raft.wait(None);
                    if wait
                        .applied_index_at_least(Some(index), "read index")
                        .await
                        .is_ok()
                    {
                        return;
                    }
                }
                Err(error) => tracing::debug!("no read index: {error}"),
            }
            tokio::time::sleep(waits.next().expect("the waits are without end")).await;
        }
    }

    /// Returns the leader's read index: the index every entry acknowledged before is at or before.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] where no leader answers.
    async fn read_index(&self) -> Result<u64> {
        match self.raft.current_leader().await {
            Some(leader) if leader == self.node => self.index().await,
            Some(leader) => {
                let host = self
                    .host_of(leader)
                    .ok_or_else(|| Error::unavailable("an unknown leader"))?;
                let message = peer::message(&(), Vec::new());
                let response = self
                    .kernel
                    .request(&host, function::READ_INDEX, message)
                    .await;
                Ok(peer::answer::<u64>(response, None)?.0)
            }
            None => Err(Error::unavailable("no leader")),
        }
    }

    /// As the leader, returns its read index.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] where this node does not lead.
    pub(crate) async fn index(&self) -> Result<u64> {
        let read = self.raft.ensure_linearizable(ReadPolicy::ReadIndex).await;
        Ok(read
            .map_err(|error| Error::unavailable(error.to_string()))?
            .index())
    }

    /// Subscribes `author` to `topic`, or its key `key`, from `start`, or after `after`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`admit::subscribe`].
    pub(crate) async fn subscribe(
        self: &Arc<Self>,
        author: Principal,
        topic: TopicName,
        key: Option<String>,
        start: Start,
        after: Option<Offset>,
    ) -> Result<Items> {
        let declaration = self.declaration()?;
        admit::subscribe(&declaration, &author, &topic, key.as_deref())?;
        self.linearize().await;
        let (sender, receiver) = Items::channel();
        let subscription = Subscription {
            member: Arc::downgrade(self),
            author,
            topic,
            key,
            start,
        };
        let task = tokio::spawn(async move {
            if let Err(error) = subscription.serve(after, &sender).await {
                drop(sender.send(Err(error)).await);
            }
        });
        Ok(Items::new(receiver, task))
    }

    /// Returns the body `hash` to `author`, verified as it is read.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`admit::read`], and [`Error::Unavailable`] where no member keeps the
    /// body yet.
    pub(crate) async fn read(&self, author: Principal, hash: Hash) -> Result<Contents> {
        tokio::time::timeout(APPEND, self.linearize())
            .await
            .map_err(Error::unavailable)?;
        let (declaration, place) = self.place()?;
        let naming = crate::blocking(|| self.store.naming(&hash))?;
        admit::read(&declaration, &author, &hash, &naming)?;
        let generation = crate::blocking(|| self.store.generation(&hash))?;
        let generation = generation.ok_or(Error::Unnamed(hash))?;
        if !place.shared && !Bodies::contains(&place, &hash, generation).await? {
            self.fetch(&place, hash, generation).await?;
        }
        Bodies::read(&place, hash, generation).await
    }

    /// Returns the body `hash` as this member keeps it, for another member.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] where this member does not keep it.
    pub(crate) async fn give(&self, hash: Hash) -> Result<Contents> {
        let (_, place) = self.place()?;
        let generation = crate::blocking(|| self.store.generation(&hash))?;
        let generation = generation.ok_or(Error::Unnamed(hash))?;
        if !Bodies::contains(&place, &hash, generation).await? {
            return Err(Error::unavailable(format!("body {hash} is not kept here")));
        }
        Bodies::read(&place, hash, generation).await
    }

    /// Keeps the body `hash`, whose bytes are `contents`, under `generation`, for another member.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Bodies::keep`].
    pub(crate) async fn keep(&self, hash: Hash, generation: u64, contents: Contents) -> Result<()> {
        let (_, place) = self.place()?;
        self.bodies.keep(&place, hash, generation, contents).await
    }

    /// Fetches the body `hash` from another member, and keeps it under `generation`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] where no other member gives it.
    async fn fetch(&self, place: &Place, hash: Hash, generation: u64) -> Result<()> {
        for other in self.others()? {
            let message = peer::message(&hash, Vec::new());
            let response = self.kernel.request(&other, function::FETCH, message).await;
            let fetched = match peer::answer::<()>(response, None) {
                Ok(((), mut streams)) if !streams.is_empty() => {
                    self.bodies
                        .keep(place, hash, generation, streams.remove(0))
                        .await
                }
                Ok(_) => Err(Error::Invalid("a fetch answered no body".into())),
                Err(error) => Err(error),
            };
            match fetched {
                Ok(()) => return Ok(()),
                Err(error) => {
                    tracing::debug!("failed to fetch body {hash} from `{other}`: {error}")
                }
            }
        }
        Err(Error::unavailable(format!("no member gives body {hash}")))
    }

    /// Gives the body `hash`, kept here under `generation`, to other voters until a majority of
    /// the voters of `declaration` keep it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] where too few voters keep it.
    async fn spread(
        &self,
        declaration: &Declaration,
        place: &Place,
        hash: Hash,
        generation: u64,
    ) -> Result<()> {
        let voters = &declaration.databases;
        let needed = voters.len() / 2 + 1;
        let mut kept = usize::from(voters.contains(&self.host));
        let others = voters.iter().filter(|voter| **voter != self.host);
        let mut given = futures::stream::FuturesUnordered::new();
        for voter in others {
            given.push(async move {
                let contents = Bodies::read(place, hash, generation).await?;
                let keep = peer::Keep { hash, generation };
                let message = peer::message(&keep, vec![contents]);
                let response = self.kernel.request(voter, function::STORE, message).await;
                peer::answer::<()>(response, None).map(|_| ())
            });
        }
        while kept < needed {
            match given.next().await {
                Some(Ok(())) => kept += 1,
                Some(Err(error)) => {
                    tracing::debug!("failed to give body {hash} to a voter: {error}")
                }
                None => {
                    return Err(Error::unavailable(format!(
                        "too few voters keep body {hash}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Answers `hello`: the member's node, and whether its group has begun.
    pub(crate) async fn hello(&self) -> Hello {
        let initialized = self.raft.is_initialized().await.unwrap_or(false);
        Hello {
            node: Some(self.node),
            initialized,
        }
    }

    /// Asks each member of the declaration which node it has, and returns the answers of those
    /// that answered.
    async fn greet(&self, hosts: &[Name]) -> BTreeMap<Name, Hello> {
        let greeted = hosts.iter().map(|host| async move {
            if *host == self.host {
                return Some((host.clone(), self.hello().await));
            }
            let response =
                self.kernel
                    .request(host, function::HELLO, peer::message(&(), Vec::new()));
            let response = tokio::time::timeout(HELLO, response).await.ok()?;
            let answered = peer::answer::<Hello>(response, None).ok()?;
            Some((host.clone(), answered.0))
        });
        let greeted = futures::future::join_all(greeted).await;
        let greeted: BTreeMap<Name, Hello> = greeted.into_iter().flatten().collect();
        let mut known = self.known.lock();
        for (host, hello) in &greeted {
            if let Some(node) = hello.node {
                known.insert(host.clone(), node);
            }
        }
        greeted
    }

    /// Returns the principal the database's own events are authored by: `database` on this host.
    fn author(&self) -> Principal {
        Principal::Component(Placement {
            component: Name::from_static(native::DATABASE),
            host: self.host.clone(),
        })
    }
}

/// Deletes the snapshots in `directory` that a member left being built or received when it
/// stopped.
///
/// # Errors
///
/// Returns the failure to read the directory or delete a file.
fn clear(directory: &std::path::Path) -> Result<()> {
    crate::blocking(|| {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == "snapshot.building" || name.starts_with("snapshot.received.") {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    })
}

/// Returns the node id of a store created by the instance of `seed` on `host` at `now`: a store
/// created again after its host lost it has another.
fn node(seed: u64, host: &Name, now: Duration) -> u64 {
    let mut hasher = blake3::Hasher::new_derive_key("locket 2026-12-14 database node");
    hasher.update(&seed.to_le_bytes());
    hasher.update(host.as_bytes());
    hasher.update(&now.as_nanos().to_le_bytes());
    let id = u64::from_le_bytes(
        hasher.finalize().as_bytes()[..8]
            .try_into()
            .expect("8 bytes"),
    );
    id.max(1)
}

/// Returns `time` in milliseconds.
pub(crate) fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// Begins the group from the first voter of the declaration, once every voter answers that it
/// has none. Returns once the group has begun, or the member is dropped.
async fn begin(member: Weak<Member>) {
    loop {
        let Some(running) = member.upgrade() else {
            return;
        };
        if running.raft.is_initialized().await.unwrap_or(true) {
            return;
        }
        if let Ok(declaration) = running.declaration()
            && declaration.databases.first() == Some(&running.host)
        {
            let greeted = running.greet(&declaration.databases).await;
            let begun = greeted.values().any(|hello| hello.initialized);
            let nodes: Option<BTreeMap<u64, Name>> = (declaration.databases.iter())
                .map(|host| Some((greeted.get(host)?.node?, host.clone())))
                .collect();
            if let (false, Some(nodes)) = (begun, nodes)
                && let Err(error) = running.raft.initialize(nodes).await
            {
                tracing::warn!("failed to begin the database: {error}");
            }
        }
        drop(running);
        tokio::time::sleep(BEGIN).await;
    }
}

/// While the member leads: brings the membership in line with the declaration, and applies the
/// topics' retention. Returns once the member is dropped.
async fn lead(member: Weak<Member>) {
    let mut reconcile = tokio::time::interval(RECONCILE);
    let mut retain = tokio::time::interval(RETAIN);
    reconcile.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    retain.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let retaining = tokio::select! {
            _ = reconcile.tick() => false,
            _ = retain.tick() => true,
        };
        let Some(running) = member.upgrade() else {
            return;
        };
        if !running.leads().await {
            continue;
        }
        let Ok(declaration) = running.declaration() else {
            continue;
        };
        let done = if retaining {
            let command = Command::Retain {
                author: running.author(),
                time: millis(running.kernel.now()),
                topics: declaration.topics.clone(),
            };
            let written = tokio::time::timeout(APPEND, running.raft.client_write(command)).await;
            match written {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(error.to_string()),
                Err(elapsed) => Err(elapsed.to_string()),
            }
        } else {
            reconciled(&running, &declaration).await
        };
        if let Err(error) = done {
            tracing::debug!("the database's leader failed: {error}");
        }
    }
}

/// Makes the next change that brings the group's membership in line with `declaration`.
async fn reconciled(member: &Member, declaration: &Declaration) -> std::result::Result<(), String> {
    let hosts: Vec<Name> = declaration
        .databases
        .iter()
        .chain(&declaration.replicas)
        .cloned()
        .collect();
    member.greet(&hosts).await;
    let metrics = member.raft.metrics().borrow_watched().clone();
    let stored = &metrics.membership_config;
    let voters: BTreeSet<u64> = stored.voter_ids().collect();
    let nodes: BTreeMap<u64, Name> = stored
        .nodes()
        .map(|(id, host)| (*id, host.clone()))
        .collect();
    let last = metrics.last_log_index.unwrap_or(0);
    let caught_up: BTreeSet<u64> = (metrics.replication.iter().flatten())
        .filter(|(_, matched)| {
            matched.as_ref().map_or(0, |matched| matched.index) + CAUGHT_UP >= last
        })
        .map(|(id, _)| *id)
        .collect();
    let known = member.known.lock().clone();
    let wanted = Wanted {
        voters: &declaration.databases,
        learners: &declaration.replicas,
        known: &known,
    };
    let Some(step) = step(&voters, &nodes, &wanted, &caught_up) else {
        return Ok(());
    };
    tracing::info!("database membership: {step:?}");
    let change = match step {
        Step::Learn(nodes) => ChangeMembers::AddNodes(nodes),
        Step::Vote(voters) => ChangeMembers::ReplaceAllVoters(voters),
        Step::Remove(nodes) => ChangeMembers::RemoveNodes(nodes),
    };
    let changed = tokio::time::timeout(APPEND, member.raft.change_membership(change, true)).await;
    match changed {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(elapsed) => Err(elapsed.to_string()),
    }
}

/// The membership a declaration wants: its voters' and learners' hosts, and the node each host
/// answered it has.
struct Wanted<'a> {
    voters: &'a [Name],
    learners: &'a [Name],
    known: &'a BTreeMap<Name, u64>,
}

/// One change of the group's membership.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// Adds these nodes as learners.
    Learn(BTreeMap<u64, Name>),
    /// Makes these nodes the voters, keeping the others as learners.
    Vote(BTreeSet<u64>),
    /// Removes these learners.
    Remove(BTreeSet<u64>),
}

/// Returns the next change that brings the membership of `voters` among `nodes` to `wanted`: the
/// nodes of wanted hosts join as learners; a learner a host wants as a voter is promoted once it
/// is `caught_up`, a voter its host no longer wants as one is demoted; and a learner no host wants
/// is removed. A wanted host whose node is not known keeps the nodes it has.
fn step(
    voters: &BTreeSet<u64>,
    nodes: &BTreeMap<u64, Name>,
    wanted: &Wanted<'_>,
    caught_up: &BTreeSet<u64>,
) -> Option<Step> {
    let hosts = wanted.voters.iter().chain(wanted.learners);
    let joining: BTreeMap<u64, Name> = hosts
        .filter_map(|host| Some((*wanted.known.get(host)?, host.clone())))
        .filter(|(node, _)| !nodes.contains_key(node))
        .collect();
    if !joining.is_empty() {
        return Some(Step::Learn(joining));
    }
    let current =
        |node: &u64, host: &Name| wanted.known.get(host).is_none_or(|known| known == node);
    let kept = voters.iter().filter(|node| {
        nodes
            .get(node)
            .is_some_and(|host| wanted.voters.contains(host) && current(node, host))
    });
    let promoted = (wanted.voters.iter())
        .filter_map(|host| wanted.known.get(host))
        .filter(|node| voters.contains(node) || caught_up.contains(node));
    let target: BTreeSet<u64> = kept.chain(promoted).copied().collect();
    if !target.is_empty() && target != *voters {
        return Some(Step::Vote(target));
    }
    let wanted_hosts: BTreeSet<&Name> = wanted.voters.iter().chain(wanted.learners).collect();
    let removed: BTreeSet<u64> = (nodes.iter())
        .filter(|(node, _)| !voters.contains(node))
        .filter(|(node, host)| !wanted_hosts.contains(host) || !current(node, host))
        .map(|(node, _)| *node)
        .collect();
    (!removed.is_empty()).then_some(Step::Remove(removed))
}

/// Fetches each body an applied event names that this member does not keep, while the
/// declaration keeps bodies on each member's disk. Returns once the member is dropped.
async fn fetch(member: Weak<Member>, mut named: mpsc::UnboundedReceiver<(Hash, u64)>) {
    let Some(running) = member.upgrade() else {
        return;
    };
    if let Ok((_, place)) = running.place()
        && let Err(error) = running.bodies.clear(&place).await
    {
        tracing::warn!("failed to clear the database's staged bodies: {error}");
    }
    let held = crate::blocking(|| running.store.held()).unwrap_or_default();
    drop(running);
    let mut pending: std::collections::VecDeque<(Hash, u64)> = held.into();
    loop {
        let (hash, generation) = match pending.pop_front() {
            Some(next) => next,
            None => match named.recv().await {
                Some(next) => next,
                None => return,
            },
        };
        let Some(running) = member.upgrade() else {
            return;
        };
        let Ok((_, place)) = running.place() else {
            continue;
        };
        if place.shared {
            continue;
        }
        let named =
            crate::blocking(|| running.store.naming(&hash)).is_ok_and(|naming| !naming.is_empty());
        let held = crate::blocking(|| running.store.generation(&hash))
            .ok()
            .flatten()
            == Some(generation);
        if !named
            || !held
            || Bodies::contains(&place, &hash, generation)
                .await
                .unwrap_or(false)
        {
            continue;
        }
        if let Err(error) = running.fetch(&place, hash, generation).await {
            tracing::debug!("failed to fetch body {hash}: {error}");
        }
    }
}

/// Every hour: deletes the bodies no longer held, from this member's disk, or from the bucket
/// while this member leads; and builds a snapshot. Returns once the member is dropped.
async fn hourly(member: Weak<Member>) {
    let mut every = tokio::time::interval_at(tokio::time::Instant::now() + HOURLY, HOURLY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let Some(running) = member.upgrade() else {
            return;
        };
        if let Err(error) = running.raft.trigger().snapshot().await {
            tracing::debug!("failed to build a snapshot: {error}");
        }
        let Ok((_, place)) = running.place() else {
            continue;
        };
        if place.shared && !running.leads().await {
            continue;
        }
        let applied = running
            .raft
            .metrics()
            .borrow_watched()
            .last_applied
            .map_or(0, |applied| applied.index);
        if let Err(error) = Bodies::sweep(&place, &running.store, applied).await {
            tracing::debug!("failed to delete the bodies no longer held: {error}");
        }
    }
}

/// Reports the member's state on its instance: running while the group has a leader. Returns
/// once the member or the instance is dropped.
async fn report(member: Weak<Member>, shared: Weak<Shared>) {
    let Some(mut metrics) = member.upgrade().map(|member| member.raft.metrics()) else {
        return;
    };
    drop(member);
    loop {
        let led = metrics.borrow_watched().current_leader.is_some();
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let state = if led { State::Running } else { State::Loading };
        shared.state.send_if_modified(|current| {
            let modified = *current != state;
            *current = state;
            modified
        });
        drop(shared);
        if metrics.changed().await.is_err() {
            return;
        }
    }
}

/// A subscription a member serves.
struct Subscription {
    member: Weak<Member>,
    author: Principal,
    topic: TopicName,
    key: Option<String>,
    start: Start,
}

impl Subscription {
    /// Sends the subscription's items on `sender`: the events after `after`, or the held events,
    /// a bookmark, then each batch and its bookmark, until the reader drops them or a declaration
    /// withdraws the author's grant.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Denied`] once a declaration withdraws the grant, and the store's failure.
    async fn serve(
        &self,
        after: Option<Offset>,
        sender: &mpsc::Sender<Result<Item>>,
    ) -> Result<()> {
        let (mut applied, mut declarations, stopped, upto) = {
            let member = self
                .member
                .upgrade()
                .ok_or_else(|| Error::unavailable("member stopped"))?;
            let view = member.store.view();
            let upto = crate::blocking(|| view.offset())?;
            let held = match (after, self.start) {
                (Some(after), _) => self.batches(&member, after, upto)?.0,
                (None, Start::All) => self.batches(&member, Offset::ZERO, upto)?.0,
                (None, Start::Newest) => {
                    let newest = crate::blocking(|| view.newest(&self.topic, self.key.as_deref()))?;
                    vec![newest]
                }
            };
            for records in held {
                for record in records {
                    if sender.send(Ok(Item::Event(record))).await.is_err() {
                        return Ok(());
                    }
                }
            }
            (
                member.store.applied(),
                member.declarations.clone(),
                member.stopped.clone(),
                upto,
            )
        };
        if sender.send(Ok(Item::Bookmark(upto))).await.is_err() {
            return Ok(());
        }
        let mut last = upto;
        loop {
            tokio::select! {
                () = stopped.cancelled() => return Err(Error::unavailable("member stopped")),
                changed = applied.changed() => if changed.is_err() {
                    return Err(Error::unavailable("member stopped"));
                },
                changed = declarations.changed() => {
                    if changed.is_err() {
                        return Err(Error::unavailable("member stopped"));
                    }
                    let declaration = declarations.borrow_and_update().clone();
                    if let Some(declaration) = declaration {
                        admit::subscribe(&declaration, &self.author, &self.topic, self.key.as_deref())?;
                    }
                    continue;
                }
            }
            let now = *applied.borrow_and_update();
            if now <= last {
                continue;
            }
            let member = self
                .member
                .upgrade()
                .ok_or_else(|| Error::unavailable("member stopped"))?;
            let (batches, found) = self.batches(&member, last, now)?;
            drop(member);
            for records in batches {
                for record in records {
                    if sender.send(Ok(Item::Event(record))).await.is_err() {
                        return Ok(());
                    }
                }
            }
            if found && sender.send(Ok(Item::Bookmark(now))).await.is_err() {
                return Ok(());
            }
            last = now;
        }
    }

    /// Returns the subscription's events after `after` and at or before `upto`, a page at a time;
    /// from a subscription that starts from the newest events, less each event its page replaces.
    /// Also returns whether the topic has any event in that range, of the subscription's key or
    /// another, after which the subscription yields a bookmark.
    fn batches(
        &self,
        member: &Member,
        after: Offset,
        upto: Offset,
    ) -> Result<(Vec<Vec<Record>>, bool)> {
        let view = member.store.view();
        let (mut pages, mut found) = (Vec::new(), false);
        let mut from = after;
        while from < upto {
            let (records, reached, any) =
                crate::blocking(|| view.events(&self.topic, self.key.as_deref(), from, upto))?;
            found |= any;
            let records = match self.start {
                Start::All => records,
                Start::Newest => newest(records),
            };
            pages.push(records);
            from = reached;
        }
        Ok((pages, found))
    }
}

/// Returns `records` less each one a later record of its key replaces.
fn newest(records: Vec<Record>) -> Vec<Record> {
    let mut last: BTreeMap<&str, Offset> = BTreeMap::new();
    for record in &records {
        last.insert(&record.key, record.offset);
    }
    let kept: BTreeSet<Offset> = last.into_values().collect();
    records
        .into_iter()
        .filter(|record| kept.contains(&record.offset))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Name = Name::from_static("a");
    const B: Name = Name::from_static("b");
    const C: Name = Name::from_static("c");

    fn step_of(
        voters: &[u64],
        nodes: &[(u64, Name)],
        wanted: (&[Name], &[Name]),
        known: &[(Name, u64)],
        caught_up: &[u64],
    ) -> Option<Step> {
        let known: BTreeMap<Name, u64> = known.iter().cloned().collect();
        let wanted = Wanted {
            voters: wanted.0,
            learners: wanted.1,
            known: &known,
        };
        step(
            &voters.iter().copied().collect(),
            &nodes.iter().cloned().collect(),
            &wanted,
            &caught_up.iter().copied().collect(),
        )
    }

    #[test]
    fn a_wanted_host_joins_as_a_learner_and_votes_once_caught_up() {
        let voters = [1];
        let known = [(A, 1), (B, 2)];
        let wanted = (&[A, B][..], &[][..]);
        let joining = step_of(&voters, &[(1, A)], wanted, &known, &[]);
        assert_eq!(joining, Some(Step::Learn(BTreeMap::from([(2, B)]))));
        let nodes = [(1, A), (2, B)];
        assert_eq!(step_of(&voters, &nodes, wanted, &known, &[]), None);
        let promoted = step_of(&voters, &nodes, wanted, &known, &[2]);
        assert_eq!(promoted, Some(Step::Vote(BTreeSet::from([1, 2]))));
    }

    #[test]
    fn a_host_no_longer_wanted_is_demoted_then_removed() {
        let nodes = [(1, A), (2, B)];
        let known = [(A, 1), (B, 2)];
        let wanted = (&[A][..], &[][..]);
        let demoted = step_of(&[1, 2], &nodes, wanted, &known, &[1, 2]);
        assert_eq!(demoted, Some(Step::Vote(BTreeSet::from([1]))));
        let removed = step_of(&[1], &nodes, wanted, &known, &[1, 2]);
        assert_eq!(removed, Some(Step::Remove(BTreeSet::from([2]))));
    }

    #[test]
    fn a_replica_is_a_learner_and_a_host_with_a_new_store_replaces_its_node() {
        let known = [(A, 1), (B, 2), (C, 5)];
        let wanted = (&[A, C][..], &[B][..]);
        let nodes = [(1, A), (2, B), (3, C), (5, C)];
        let replaced = step_of(&[1, 3], &nodes, wanted, &known, &[1, 2, 5]);
        assert_eq!(replaced, Some(Step::Vote(BTreeSet::from([1, 5]))));
        let removed = step_of(&[1, 5], &nodes, wanted, &known, &[1, 2, 5]);
        assert_eq!(removed, Some(Step::Remove(BTreeSet::from([3]))));
        assert_eq!(
            step_of(&[1, 5], &[(1, A), (2, B), (5, C)], wanted, &known, &[]),
            None
        );
    }

    #[test]
    fn an_unknown_host_keeps_its_nodes() {
        let wanted = (&[A, B][..], &[][..]);
        let nodes = [(1, A), (2, B)];
        assert_eq!(step_of(&[1, 2], &nodes, wanted, &[(A, 1)], &[]), None);
    }

    #[test]
    fn a_page_from_the_newest_events_omits_what_it_replaces() {
        let record = |offset: u64, key: &str| Record {
            topic: TopicName::from_static("test:notes@1"),
            offset: Offset::from(offset),
            key: key.to_owned(),
            value: Some(vec![]),
            body: None,
            author: Principal::Operator,
            time: 0,
        };
        let page = vec![record(1, "a"), record(2, "c"), record(3, "a")];
        let kept: Vec<u64> = newest(page)
            .iter()
            .map(|record| u64::from(record.offset))
            .collect();
        assert_eq!(kept, [2, 3]);
    }
}
