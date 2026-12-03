//! The apps a host runs: [`load`], each app of its process configuration compiled, its domain's
//! handler and its failures; [`Runner`], a pool of workers handing an app the records of its
//! inputs; and [`Keeper`], beside a store host's blob store, keeping each blob the apps' topics
//! name.
//!
//! An app that fails to load answers its domain `503` with why, and the host records every app it
//! runs and each that failed in its [`Load`] as its process starts ([`Recorder`]), so `status`
//! shows it and the keepers find the app's topics; the process runs on.
//!
//! A runner's workers each take an unacknowledged record of the app's inputs, oldest first, and
//! hand it to a new instance, a failure or a retry again after a backoff. A worker commits the
//! records the app appended and the record's [`Position`] in one batch on the app's topic
//! `<app>/position`, conditional on that topic's newest record, as a builder takes a job: a
//! conflict means another worker committed, so the runner refolds and drops its answer if the
//! record is now acknowledged, and commits again otherwise. Any number of hosts run one app, each
//! with [`available_parallelism`](std::thread::available_parallelism) workers; a record is handed
//! at least once and its records are committed once, in no order across records.
//!
//! A blob a committed record names is held under the app's prefix `produced-<app>` in the running
//! host's store, tagged before the commit, until a store host holds it. Every store host tags
//! under [`KEPT`] the blobs of each key's newest entry ([`Changelog::blobs`]) and fetches them
//! from the entry's author, so a superseded entry's blobs are released.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZero;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use app::{App, Context, Entry, Handled, Output};
use futures_util::future::{BoxFuture, FutureExt as _, select_ok};
use identity::{EndpointId, Host, Id, Name, Report};
use iroh_blobs::{Hash, HashAndFormat};
use log::{Batch, Log, Offset, Record, Writer};
use object::{Prefix, Store};
use protocol::Folds;
use protocol::app::{self as records, Changelog, Load, Loads, POSITION, Position, Positions};
use protocol::process;
use tokio::sync::{Mutex, watch};
use tokio::task::{JoinError, JoinSet};
use tracing::{debug, info, warn};

use super::supervisor::{Backoff, Ended, Restart, Task};
use crate::install;

/// The prefix of the blobs a store host keeps for the apps.
const KEPT: Prefix = Prefix::from_static("app");

/// The interval at which a store host that is this host is asked whether it keeps a blob.
const KEEPS: Duration = Duration::from_secs(1);

/// The apps a host runs, loaded: the handler of each one's domain, each that has inputs, and the
/// [`Load`] that records them.
#[derive(Default)]
pub(crate) struct Loaded {
    /// The handler of each app's domain: the app's, or one answering `503` with why it failed.
    pub(crate) domains: BTreeMap<String, gateway::Handler>,
    /// Each app that loaded and has inputs.
    pub(crate) handlers: Vec<App>,
    /// Every app, and each that failed to load, with why.
    pub(crate) load: Load,
}

/// Loads each app of `apps`, a host's process configuration's, in `engine`.
///
/// An app fails to load when its component fails to compile or link, and when it states a domain
/// and exports no `wasi:http/handler`.
pub(crate) fn load(engine: &app::Apps, apps: &BTreeMap<Name, process::App>) -> Loaded {
    let mut loaded = Loaded::default();
    for (name, declared) in apps {
        loaded.load.apps.insert(name.clone());
        let app = engine
            .load(name.clone(), &declared.component)
            .map_err(|error| Report::new(&error).to_string())
            .and_then(|app| {
                if declared.domain.is_some() && !app.serves() {
                    return Err(String::from(
                        "exports no `wasi:http/handler`, which its domain needs",
                    ));
                }
                Ok(app)
            });
        let handler = match app {
            Ok(app) => {
                if app.inputs().next().is_some() {
                    loaded.handlers.push(app.clone());
                }
                gateway::app(app)
            }
            Err(why) => {
                warn!(app = %name, error = %why, "app failed to load");
                let handler = gateway::unloaded(format!("app `{name}` failed to load: {why}"));
                loaded.load.failed.insert(name.clone(), why);
                handler
            }
        };
        if let Some(domain) = &declared.domain {
            loaded.domains.insert(domain.clone(), handler);
        }
    }
    loaded
}

/// Appends `load`, `host`'s, unless its newest `Load` is the same, or it has none and `load`
/// names no app.
///
/// # Errors
///
/// The fold of `load` failing, and the log refusing or failing to answer the append.
pub(crate) async fn record(log: &Log, host: Id<Host>, load: &Load) -> Result<()> {
    let loads = log.fold(Loads::insert).await?;
    let same = (loads.borrow().of(host)).map_or(load.apps.is_empty(), |newest| newest == load);
    if same {
        return Ok(());
    }
    log.writer().commit(Batch::new().put(load)).await?;
    Ok(())
}

/// The task that records the apps a host runs and each that failed to load once its process
/// starts ([`record`]).
#[derive(Debug)]
pub(crate) struct Recorder {
    log: Log,
    host: Id<Host>,
    load: Load,
}

impl Recorder {
    /// Returns the task that records `load`, `host`'s, in `log`.
    pub(crate) fn new(log: &Log, host: Id<Host>, load: Load) -> Self {
        Recorder {
            log: log.clone(),
            host,
            load,
        }
    }
}

impl Task for Recorder {
    const NAME: &'static str = "load";
    const RESTART: Restart = Restart::Always;

    /// Records the load ([`record`]), then holds.
    async fn run(&mut self, _: &mut Folds) -> Result<()> {
        record(&self.log, self.host, &self.load).await?;
        std::future::pending().await
    }
}

/// The apps' topics, each folded once followed, into one value.
#[derive(Debug)]
struct Changelogs {
    log: Log,
    value: watch::Sender<BTreeMap<String, Changelog>>,
    folds: BTreeMap<String, watch::Receiver<()>>,
}

impl Changelogs {
    /// Returns no topic of `log` followed.
    fn new(log: &Log) -> Self {
        Changelogs {
            log: log.clone(),
            value: watch::Sender::new(BTreeMap::new()),
            folds: BTreeMap::new(),
        }
    }

    /// Folds `topic` into the value, unless it is followed, and returns once its history is
    /// folded.
    ///
    /// # Errors
    ///
    /// Those of [`Log::fold_on`].
    async fn follow(&mut self, topic: &str) -> Result<()> {
        if self.folds.contains_key(topic) {
            return Ok(());
        }
        let (value, name) = (self.value.clone(), topic.to_owned());
        let insert = move |(): &mut (), record: Record<Entry>| {
            value.send_modify(|changelogs| {
                changelogs.entry(name.clone()).or_default().insert(record);
            });
        };
        let fold = self.log.fold_on(topic.to_owned(), insert).await;
        let fold = fold.with_context(|| format!("failed to fold topic `{topic}`"))?;
        self.folds.insert(topic.to_owned(), fold);
        Ok(())
    }

    /// Returns the value, each followed topic's changelog.
    fn subscribe(&self) -> watch::Receiver<BTreeMap<String, Changelog>> {
        self.value.subscribe()
    }

    /// Returns each blob a key's newest entry of a followed topic names, with its author.
    fn blobs(&self) -> BTreeMap<Hash, EndpointId> {
        let changelogs = self.value.borrow();
        changelogs.values().flat_map(Changelog::blobs).collect()
    }
}

/// What a runner has folded of each of an app's inputs, by topic.
type Queue = BTreeMap<String, Pending>;

/// What a runner has folded of one of an app's inputs: its records not yet acknowledged when
/// folded, by offset, and the offset past its newest record folded.
#[derive(Debug, Default)]
struct Pending {
    records: BTreeMap<Offset, Record<Entry>>,
    past: Offset,
}

impl Pending {
    /// Returns the offset before which every record of `input` is acknowledged once `handled`
    /// is, as `positions` acknowledge the others: the lowest record here neither `handled` nor
    /// acknowledged, or, with none, the offset past the newest record folded, since the input
    /// is folded in order.
    fn committed(&self, positions: &Positions, input: &str, handled: Offset) -> Offset {
        let open = self.records.keys().copied();
        let mut open =
            open.filter(|offset| *offset != handled && !positions.is_acknowledged(input, *offset));
        open.next().unwrap_or(self.past)
    }
}

/// What became of a worker's commit.
enum Committed {
    /// The worker's batch is committed.
    Own,
    /// Another worker's batch acknowledged the record first.
    Other,
}

/// An app a host runs: a pool of workers handing it each record of its inputs, its records
/// committed.
pub(crate) struct Runner {
    app: App,
    host: Id<Host>,
    position: String,
    writer: Writer,
    store: Store,
    folds: Folds,
    positions: watch::Receiver<Positions>,
    queue: watch::Sender<Queue>,
    /// The inputs' folds, which fill the queue while held.
    _inputs: Vec<watch::Receiver<()>>,
    /// The blobs held under `prefix`; its lock is held through each commit, so a runner's commits
    /// are one at a time.
    produced: Mutex<BTreeSet<Hash>>,
    prefix: Prefix,
    workers: usize,
    first: Duration,
}

impl Runner {
    /// Returns the runner of `app` on `host`, handed the records of its inputs not yet
    /// acknowledged, with `store` holding the blobs it produces; each failed call is tried again
    /// after a backoff from `first`.
    ///
    /// # Errors
    ///
    /// A fold of `log` failing, and the store failing to list or set its tags.
    pub(crate) async fn new(
        app: App,
        log: &Log,
        store: Store,
        folds: Folds,
        host: Id<Host>,
        first: Duration,
    ) -> Result<Self> {
        let position = records::topic(app.name(), POSITION);
        let positions = log.fold_on(position.clone(), Positions::insert).await?;
        let queue = watch::Sender::new(Queue::new());
        let mut followed = Vec::new();
        let inputs: Vec<String> = app.inputs().map(str::to_owned).collect();
        for input in inputs {
            let floor = positions.borrow().committed(&input);
            let (queue, name) = (queue.clone(), input.clone());
            let insert = move |(): &mut (), record: Record<Entry>| {
                queue.send_modify(|queue| {
                    let pending = queue.entry(name.clone()).or_default();
                    pending.past = record.offset.next();
                    if record.offset >= floor {
                        pending.records.insert(record.offset, record);
                    }
                });
            };
            followed.push(log.fold_on(input, insert).await?);
        }
        let prefix = format!("produced-{}", app.name()).parse::<Prefix>();
        let prefix = prefix.expect("an app's name holds no `/`");
        let runner = Runner {
            app,
            host,
            position,
            writer: log.writer(),
            store,
            folds,
            positions,
            queue,
            _inputs: followed,
            produced: Mutex::new(BTreeSet::new()),
            prefix,
            workers: std::thread::available_parallelism().map_or(1, NonZero::get),
            first,
        };
        let pending = runner.pending(log).await?;
        *runner.produced.lock().await = pending;
        Ok(runner)
    }

    /// Returns the blobs held under the runner's prefix that a key's newest entry of the app's
    /// topics still names, setting the tags to them: those a crash left held before or after
    /// their commit.
    async fn pending(&self, log: &Log) -> Result<BTreeSet<Hash>> {
        let held: BTreeSet<Hash> = (self.store.tagged(&self.prefix).await?)
            .into_iter()
            .map(|content| content.hash)
            .collect();
        let mut state = Changelogs::new(log);
        let topics: Vec<String> = self
            .positions
            .borrow()
            .topics()
            .map(str::to_owned)
            .collect();
        for topic in &topics {
            state.follow(topic).await?;
        }
        let named: BTreeSet<Hash> = state.blobs().into_keys().collect();
        let pending: BTreeSet<Hash> = held.intersection(&named).copied().collect();
        self.hold(&pending).await?;
        Ok(pending)
    }

    /// Returns the unacknowledged record of the lowest offset of any input outside `taken`,
    /// dropping each acknowledged record from the queue.
    fn next(&self, taken: &BTreeSet<(String, Offset)>) -> Option<(String, Record<Entry>)> {
        {
            let positions = self.positions.borrow();
            self.queue.send_if_modified(|queue| {
                let count = |queue: &Queue| -> usize {
                    queue.values().map(|pending| pending.records.len()).sum()
                };
                let before = count(queue);
                for (input, pending) in queue.iter_mut() {
                    let records = &mut pending.records;
                    records.retain(|offset, _| !positions.is_acknowledged(input, *offset));
                }
                before != count(queue)
            });
        }
        let queue = self.queue.borrow();
        let records = queue.iter().flat_map(|(input, pending)| {
            let records = pending.records.values();
            records.map(move |record| (input, record))
        });
        let free =
            records.filter(|(input, record)| !taken.contains(&((*input).clone(), record.offset)));
        let (input, record) = free.min_by_key(|(_, record)| record.offset)?;
        Some((input.clone(), record.clone()))
    }

    /// Hands `record` of `input` to the app until it is done or rejects it, waiting a backoff
    /// after each failure or retry, and commits what it appended; a record whose value is no
    /// value of the type the app takes is acknowledged with nothing appended.
    ///
    /// # Errors
    ///
    /// A fold ending, and the store failing to set its tags.
    async fn handle(&self, input: &str, record: &Record<Entry>) -> Result<()> {
        let mut waits = Backoff::new(self.first);
        let app = self.app.name().clone();
        loop {
            let why = match self.call(input, record).await {
                Ok(Handled::Done { outputs, added }) => {
                    match self.commit(input, record, &outputs).await {
                        Ok(Committed::Own) => {
                            drop(added);
                            return self.release(&outputs).await;
                        }
                        Ok(Committed::Other) => return Ok(()),
                        Err(error) => format!("{error:#}"),
                    }
                }
                Ok(Handled::Reject(why)) => {
                    warn!(%app, %input, offset = %record.offset, %why, "app rejected record");
                    match self.commit(input, record, &[]).await {
                        Ok(_) => return Ok(()),
                        Err(error) => format!("{error:#}"),
                    }
                }
                Ok(Handled::Retry(why)) => why,
                Err(error @ app::Error::Invalid { .. }) => {
                    let error = Report::new(&error);
                    warn!(%app, %input, offset = %record.offset, %error, "record is no value the app takes");
                    match self.commit(input, record, &[]).await {
                        Ok(_) => return Ok(()),
                        Err(error) => format!("{error:#}"),
                    }
                }
                Err(error) => Report::new(&error).to_string(),
            };
            let wait = waits.next();
            warn!(%app, %input, offset = %record.offset, %why, ?wait, "handing record to app again");
            tokio::time::sleep(wait).await;
        }
    }

    /// Hands `record` of `input` to the app in a new instance.
    ///
    /// # Errors
    ///
    /// Those of [`App::handle_record`].
    async fn call(&self, input: &str, record: &Record<Entry>) -> app::Result<Handled> {
        let providers = {
            let folds = self.folds.borrow();
            let declared = folds.declaration().map(install::providers);
            let mut providers = declared.unwrap_or_default();
            providers.push(record.author);
            providers
        };
        let context = Context {
            store: self.store.clone(),
            providers,
        };
        self.app.handle_record(input, record, context).await
    }

    /// Commits `outputs`, each on the app's topic it names, and the acknowledgement of `record`
    /// of `input`, in one batch conditional on the newest record of the app's `position`, once
    /// the blobs the outputs name are tagged as produced; and returns once the fold of `position`
    /// holds the batch. A conflict refolds and commits again, unless the record is acknowledged
    /// then.
    ///
    /// # Errors
    ///
    /// The store failing to tag, the log failing to answer the commit or refusing it, and the
    /// fold failing or outlasting [`log::ANSWER`].
    async fn commit(
        &self,
        input: &str,
        record: &Record<Entry>,
        outputs: &[Output],
    ) -> Result<Committed> {
        let mut produced = self.produced.lock().await;
        let app = self.app.name().clone();
        let topics: BTreeSet<String> = outputs
            .iter()
            .map(|output| records::topic(&app, &output.name))
            .collect();
        let blobs = outputs.iter().flat_map(|output| output.entry.blobs.iter());
        let held: BTreeSet<Hash> = produced.iter().chain(blobs).copied().collect();
        loop {
            let (acknowledged, newest, committed) = {
                let positions = self.positions.borrow();
                let queue = self.queue.borrow();
                let pending = queue
                    .get(input)
                    .expect("a record handed is of an input folded");
                let committed = pending.committed(&positions, input, record.offset);
                let acknowledged = positions.is_acknowledged(input, record.offset);
                (acknowledged, positions.newest(), committed)
            };
            if acknowledged {
                debug!(%app, %input, offset = %record.offset, "another worker committed the record");
                return Ok(Committed::Other);
            }
            self.hold(&held).await?;
            let position = Position {
                input: input.to_owned(),
                handled: record.offset,
                committed,
                topics: topics.clone(),
            };
            let mut batch = Batch::new();
            batch.put_after_on(self.position.clone(), &position, newest);
            for output in outputs {
                batch.put_on(records::topic(&app, &output.name), &output.entry);
            }
            match self.writer.commit(&batch).await {
                Ok(offsets) => {
                    *produced = held;
                    self.folded(offsets.start).await?;
                    info!(%app, %input, offset = %record.offset, outputs = outputs.len(), "handled record");
                    return Ok(Committed::Own);
                }
                Err(log::Error::Conflict { found, .. }) => {
                    self.hold(&produced).await?;
                    debug!(%app, %input, offset = %record.offset, "another worker committed first");
                    self.folded(found).await?;
                }
                Err(error) => {
                    *produced = held;
                    return Err(error).context("failed to commit an app's records");
                }
            }
        }
    }

    /// Returns once the fold of the app's `position` holds the record at `offset`.
    ///
    /// # Errors
    ///
    /// The fold ending or outlasting [`log::ANSWER`].
    async fn folded(&self, offset: Offset) -> Result<()> {
        let mut positions = self.positions.clone();
        let folded = positions.wait_for(|positions| positions.newest() >= Some(offset));
        tokio::time::timeout(log::ANSWER, folded)
            .await
            .context("timed out waiting for the app's position to be folded")?
            .context("log stream ended")?;
        Ok(())
    }

    /// Returns once a store host holds each blob `outputs` name, releasing each from the
    /// runner's prefix.
    ///
    /// # Errors
    ///
    /// The store failing to set its tags.
    async fn release(&self, outputs: &[Output]) -> Result<()> {
        let blobs: BTreeSet<Hash> = outputs
            .iter()
            .flat_map(|output| output.entry.blobs.iter().copied())
            .collect();
        for blob in blobs {
            self.kept(blob).await?;
        }
        Ok(())
    }

    /// Returns once a store host holds `blob`, then releases it from the runner's prefix.
    ///
    /// # Errors
    ///
    /// The store failing to set its tags.
    async fn kept(&self, blob: Hash) -> Result<()> {
        let mut folds = self.folds.clone();
        loop {
            let stores = {
                let folds = folds.borrow();
                folds.declaration().map(|declaration| {
                    let topology = declaration.payload.topology();
                    let stores = topology.roles().store();
                    let ids = stores.filter_map(|name| topology.hosts().get(name).copied());
                    ids.collect::<Vec<Id<Host>>>()
                })
            };
            let stores = stores.unwrap_or_default();
            if stores.is_empty() {
                folds.changed().await.context("log stream ended")?;
                continue;
            }
            let observed = stores.into_iter().map(|store| self.holds(store, blob));
            match select_ok(observed).await {
                Ok(((), _)) => break,
                Err(error) => {
                    debug!(%blob, error = %format_args!("{error:#}"), "no store host holds a blob yet");
                    tokio::time::sleep(KEEPS).await;
                }
            }
        }
        let mut produced = self.produced.lock().await;
        produced.remove(&blob);
        self.hold(&produced).await
    }

    /// Returns once `store`, a store host, holds `blob` as [`Store::await_completion`] states:
    /// in its bucket when it has one, and whole on its disk otherwise. Where `store` is this
    /// host, whose store holds what it produced, the blob is first kept under [`KEPT`].
    fn holds(&self, store: Id<Host>, blob: Hash) -> BoxFuture<'_, Result<()>> {
        let content = HashAndFormat::raw(blob);
        let peer = EndpointId::from(store);
        async move {
            if store == self.host {
                while !self.store.tagged(&KEPT).await?.contains(&content) {
                    tokio::time::sleep(KEEPS).await;
                }
            }
            self.store.await_completion(content, peer).await?;
            Ok(())
        }
        .boxed()
    }

    /// Makes the tags under the runner's prefix exactly `blobs`.
    ///
    /// # Errors
    ///
    /// The store failing to set its tags.
    async fn hold(&self, blobs: &BTreeSet<Hash>) -> Result<()> {
        let contents = blobs.iter().copied().map(HashAndFormat::raw);
        self.store.tag(&self.prefix, contents).await?;
        Ok(())
    }
}

impl Task for Arc<Runner> {
    const NAME: &'static str = "runner";
    const RESTART: Restart = Restart::Always;

    /// Hands each record of the app's inputs to a worker, at most the runner's workers at once,
    /// once a store host holds each blob a crash left held.
    ///
    /// # Errors
    ///
    /// The store failing to set its tags, and [`Ended`]. A worker's panic unwinds from here.
    async fn run(&mut self, _: &mut Folds) -> Result<()> {
        let runner = Arc::clone(self);
        let pending = runner.produced.lock().await.clone();
        for blob in pending {
            runner.kept(blob).await?;
        }
        let (mut queue, mut positions) = (runner.queue.subscribe(), runner.positions.clone());
        let mut working: JoinSet<Result<(String, Offset)>> = JoinSet::new();
        let mut taken: BTreeSet<(String, Offset)> = BTreeSet::new();
        loop {
            while working.len() < runner.workers {
                let Some((input, record)) = runner.next(&taken) else {
                    break;
                };
                taken.insert((input.clone(), record.offset));
                let worker = Arc::clone(&runner);
                working.spawn(async move {
                    worker.handle(&input, &record).await?;
                    Ok((input, record.offset))
                });
            }
            tokio::select! {
                Some(done) = working.join_next() => {
                    let done = match done.map_err(JoinError::try_into_panic) {
                        Ok(done) => done,
                        Err(Ok(panic)) => std::panic::resume_unwind(panic),
                        Err(Err(cancelled)) => Err(cancelled.into()),
                    };
                    let (input, offset) = done?;
                    taken.remove(&(input, offset));
                }
                changed = queue.changed() => changed.map_err(|_| Ended)?,
                changed = positions.changed() => changed.map_err(|_| Ended)?,
            }
        }
    }
}

/// Beside a store host's blob store: the apps' topics folded, and the blobs each key's newest
/// entry names kept under [`KEPT`] and fetched from the entry's author. The apps are those the
/// hosts' newest [`Load`]s name, and their topics those each app's `position` names.
pub(crate) struct Keeper {
    store: Store,
    log: Log,
    loads: watch::Receiver<Loads>,
    positions: BTreeMap<Name, watch::Receiver<Positions>>,
    state: Changelogs,
    changelogs: watch::Receiver<BTreeMap<String, Changelog>>,
}

impl Keeper {
    /// Returns the keeper of `store`, folding the apps' topics of `log`.
    ///
    /// # Errors
    ///
    /// The fold of `load` failing.
    pub(crate) async fn new(store: Store, log: &Log) -> Result<Self> {
        let state = Changelogs::new(log);
        Ok(Keeper {
            store,
            log: log.clone(),
            loads: log.fold(Loads::insert).await?,
            positions: BTreeMap::new(),
            changelogs: state.subscribe(),
            state,
        })
    }

    /// Follows every app's `position` and topics, tags exactly the blobs their keys' newest
    /// entries name, and fetches each the store lacks from its entry's author, then the
    /// providers of the newest `Declaration` of `folds`.
    ///
    /// # Errors
    ///
    /// A topic's fold failing, the store failing to tag, and the first blob that failed to fetch.
    async fn reconcile(&mut self, folds: &Folds) -> Result<()> {
        let apps: Vec<Name> = self.loads.borrow().apps().into_iter().cloned().collect();
        for app in apps {
            if !self.positions.contains_key(&app) {
                let topic = records::topic(&app, POSITION);
                let fold = self.log.fold_on(topic, Positions::insert).await;
                let fold =
                    fold.with_context(|| format!("failed to fold app `{app}`'s position"))?;
                self.positions.insert(app, fold);
            }
        }
        let topics: BTreeSet<String> = self
            .positions
            .values()
            .flat_map(|fold| {
                fold.borrow()
                    .topics()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
        for topic in &topics {
            self.state.follow(topic).await?;
        }
        let kept = self.state.blobs();
        let contents = kept.keys().copied().map(HashAndFormat::raw);
        self.store.tag(&KEPT, contents).await?;
        let providers = {
            let folds = folds.borrow();
            folds
                .declaration()
                .map(install::providers)
                .unwrap_or_default()
        };
        for (blob, author) in kept {
            let providers = std::iter::once(author).chain(providers.iter().copied());
            let fetched = self.store.fetch(HashAndFormat::raw(blob), providers).await;
            fetched.with_context(|| format!("failed to fetch blob `{blob}`"))?;
        }
        Ok(())
    }
}

impl Task for Keeper {
    const NAME: &'static str = "keeper";
    const RESTART: Restart = Restart::Always;

    /// Keeps the apps' blobs ([`Keeper::reconcile`]), and waits for the hosts' `Load`s, an app's
    /// `position` or a followed topic to change.
    async fn run(&mut self, folds: &mut Folds) -> Result<()> {
        self.reconcile(folds).await?;
        let positions = (self.positions.values_mut()).map(|fold| fold.changed().boxed());
        let positions =
            futures_util::future::select_all(positions.chain([std::future::pending().boxed()]));
        tokio::select! {
            changed = self.loads.changed() => changed.map_err(|_| Ended)?,
            changed = self.changelogs.changed() => changed.map_err(|_| Ended)?,
            (changed, _, _) = positions => changed.map_err(|_| Ended)?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use identity::Name;
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{Endpoint, RelayMode, SecretKey};
    use log::server::Server;
    use protocol::{Declaration, Deploys, Roles, Statuses, Topology};
    use tempfile::TempDir;

    use super::*;
    use crate::tasks::supervisor::Supervisor;

    /// The app template's component, as the flake built it.
    const COMPONENT: &str = env!("LOCKET_TEMPLATE_COMPONENT");

    /// The template's app, whose name its package's namespace is.
    const APP: &str = "app-template";

    /// The topic the template is handed.
    const NOTES: &str = "app-template/notes";

    /// The topic the template appends each note to, shouted.
    const SHOUTED: &str = "app-template/shouted";

    /// The longest a test waits for a state.
    const WAIT: Duration = Duration::from_secs(30);

    /// A host of the test's locket: its endpoint, its blob store served on it, and its log client.
    struct Peer {
        endpoint: Endpoint,
        store: Store,
        log: Log,
        _router: Router,
    }

    impl Peer {
        /// Returns the host under the key of `seed`, found through `lookup`, writing to `server`.
        async fn new(seed: u8, lookup: &MemoryLookup, server: &Server) -> Peer {
            let endpoint = Endpoint::builder(presets::Minimal)
                .secret_key(SecretKey::from_bytes(&[seed; 32]))
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr("127.0.0.1:0")
                .expect("a loopback address")
                .address_lookup(lookup.clone())
                .bind()
                .await
                .expect("an endpoint");
            lookup.add_endpoint_info(endpoint.addr());
            let store = Store::memory(&endpoint);
            let router = Router::builder(endpoint.clone())
                .accept(object::ALPN, store.clone())
                .spawn();
            Peer {
                log: server.client(&endpoint),
                endpoint,
                store,
                _router: router,
            }
        }

        /// Returns the host's id.
        fn id(&self) -> Id<Host> {
            self.endpoint.id().to_string().parse().expect("an id")
        }
    }

    /// A locket of two hosts over one log: `runner`, which runs the template, and `store`, its
    /// store host, which the newest `Declaration` names.
    struct Locket {
        _dir: TempDir,
        runner: Peer,
        store: Peer,
        folds: Folds,
    }

    impl Locket {
        /// Returns the locket, its log in a new directory.
        async fn new() -> Locket {
            let dir = tempfile::tempdir().expect("a directory");
            let server = Server::open(dir.path().join("log"), |_: &EndpointId, _: &str| true);
            let server = server.expect("a log");
            let lookup = MemoryLookup::new();
            let runner = Peer::new(1, &lookup, &server).await;
            let store = Peer::new(2, &lookup, &server).await;
            let name = |text: &str| text.parse::<Name>().expect("a name");
            let hosts = [("runner", runner.id()), ("store", store.id())];
            let hosts = hosts
                .into_iter()
                .map(|(text, id)| (name(text), id))
                .collect();
            let roles = Roles::new(vec![name("store")], Vec::new()).expect("the roles");
            let topology = Topology::new(hosts, roles).expect("a topology");
            let declaration = Record {
                offset: Offset::from(0),
                time: jiff::Timestamp::UNIX_EPOCH,
                author: SecretKey::from_bytes(&[9; 32]).public(),
                payload: Declaration::new(topology, BTreeMap::new()).expect("a declaration"),
            };
            let folds = Folds::new(
                watch::channel(Some(declaration)).1,
                watch::channel(Deploys::default()).1,
                watch::channel(Statuses::default()).1,
            );
            Locket {
                _dir: dir,
                runner,
                store,
                folds,
            }
        }

        /// Returns a runner of the template on `host`, with `workers` workers.
        async fn runner(&self, host: &Peer, workers: usize) -> Runner {
            let apps = app::Apps::new().expect("the engine");
            let template = apps.load(APP.parse().expect("a name"), Path::new(COMPONENT));
            let template = template.expect("the template loads");
            let log = &host.log;
            let store = host.store.clone();
            let (host, folds) = (host.id(), self.folds.clone());
            let first = Duration::from_millis(10);
            let runner = Runner::new(template, log, store, folds, host, first).await;
            Runner {
                workers,
                ..runner.expect("the runner")
            }
        }

        /// Returns a supervisor of no task over the locket's folds.
        fn supervisor(&self) -> Supervisor {
            Supervisor::new(self.folds.clone(), Duration::from_millis(10))
        }

        /// Commits the note of `key` holding `text` and naming `blobs` on the template's `notes`.
        async fn note(&self, key: &str, text: &str, blobs: Vec<Hash>) -> Offset {
            let entry = Entry {
                key: key.as_bytes().to_vec(),
                value: Some(format!("{{text: {text:?}}}")),
                blobs,
            };
            let mut batch = Batch::new();
            batch.put_on(NOTES, &entry);
            let committed = self.runner.log.writer().commit(&batch).await;
            committed.expect("the record is committed").start
        }

        /// Returns the fold of the template's `position`.
        async fn positions(&self) -> watch::Receiver<Positions> {
            let topic = records::topic(&APP.parse().expect("a name"), POSITION);
            let fold = self.runner.log.fold_on(topic, Positions::insert).await;
            fold.expect("the fold")
        }

        /// Returns the fold of every record of the template's `shouted`.
        async fn shouted(&self) -> watch::Receiver<Vec<Record<Entry>>> {
            let fold = self.runner.log.fold_on(SHOUTED, Vec::push).await;
            fold.expect("the fold")
        }
    }

    /// Returns the value `fold` holds once `reached` accepts it; panics naming `what` if [`WAIT`]
    /// passes first.
    async fn reached<S: Clone>(
        fold: &mut watch::Receiver<S>,
        what: &str,
        reached: impl FnMut(&S) -> bool,
    ) -> S {
        tokio::time::timeout(WAIT, fold.wait_for(reached))
            .await
            .unwrap_or_else(|_| panic!("{what} within {WAIT:?}"))
            .unwrap_or_else(|_| panic!("the fold ends before {what}"))
            .clone()
    }

    /// Returns the hashes `store` keeps under `prefix`.
    async fn tagged(store: &Store, prefix: &Prefix) -> BTreeSet<Hash> {
        let kept = store.tagged(prefix).await.expect("the record");
        kept.into_iter().map(|content| content.hash).collect()
    }

    /// Returns once `store` tags exactly `expected` under `prefix`; panics naming `what` if
    /// [`WAIT`] passes first.
    async fn tags_become(store: &Store, prefix: &Prefix, expected: &BTreeSet<Hash>, what: &str) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while tagged(store, prefix).await != *expected {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{what} within {WAIT:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // A host crashes between handing a record and committing what the app appended: nothing of
    // the call is in the log, so the next process hands the record again and commits it once.
    #[tokio::test(flavor = "multi_thread")]
    async fn record_handed_before_a_crash_is_handed_again_and_committed_once() {
        let locket = Locket::new().await;
        let first = locket.note("page", "a", Vec::new()).await;
        let crashed = locket.runner(&locket.runner, 1).await;
        let (input, record) = crashed.next(&BTreeSet::new()).expect("a record");
        assert_eq!((input.as_str(), record.offset), (NOTES, first));
        let answered = crashed.call(&input, &record).await.expect("an answer");
        assert!(matches!(answered, Handled::Done { .. }), "{answered:?}");
        drop((answered, crashed));

        let mut positions = locket.positions().await;
        assert!(!positions.borrow().is_acknowledged(NOTES, first));
        let mut running = locket.supervisor();
        running.spawn(Arc::new(locket.runner(&locket.runner, 1).await));
        let mut shouted = locket.shouted().await;
        let what = "the note shouted";
        let records = reached(&mut shouted, what, |records| !records.is_empty()).await;
        assert_eq!(records[0].payload.value.as_deref(), Some(r#"{text: "A"}"#));
        let what = "the note acknowledged";
        reached(&mut positions, what, |positions| {
            positions.is_acknowledged(NOTES, first)
        })
        .await;

        locket.note("page", "b", Vec::new()).await;
        let records = reached(&mut shouted, "the next note shouted", |records| {
            records.len() == 2
        })
        .await;
        assert_eq!(records[1].payload.value.as_deref(), Some(r#"{text: "B"}"#));
        running.shutdown().await;
    }

    /// Returns the record of `payload` at `offset`.
    fn at<T>(offset: u64, payload: T) -> Record<T> {
        Record {
            offset: Offset::from(offset),
            time: jiff::Timestamp::UNIX_EPOCH,
            author: SecretKey::from_bytes(&[2; 32]).public(),
            payload,
        }
    }

    // An acknowledgement moves the input's committed offset past every record acknowledged: to
    // the lowest record still open, or, once none is, past the newest record folded, even when
    // the record it acknowledges is not the newest.
    #[test]
    fn the_last_acknowledgement_commits_past_every_record() {
        let note = |offset: u64| {
            let payload = Entry {
                key: offset.to_string().into_bytes(),
                value: None,
                blobs: Vec::new(),
            };
            (Offset::from(offset), at(offset, payload))
        };
        let acknowledged = |offset: u64, handled: u64, committed: u64| {
            let position = Position {
                input: String::from(NOTES),
                handled: Offset::from(handled),
                committed: Offset::from(committed),
                topics: BTreeSet::new(),
            };
            at(offset, position)
        };
        let mut positions = Positions::default();
        positions.insert(acknowledged(24, 23, 21));
        let pending = Pending {
            records: [21, 22, 23].map(note).into(),
            past: Offset::from(24),
        };
        let committed = |handled| pending.committed(&positions, NOTES, Offset::from(handled));
        assert_eq!(committed(22), Offset::from(21));
        assert_eq!(committed(21), Offset::from(22));
        positions.insert(acknowledged(25, 21, 22));
        let committed = |handled| pending.committed(&positions, NOTES, Offset::from(handled));
        assert_eq!(committed(22), Offset::from(24));
    }

    // Two hosts' runners of one app, each a pool of workers with its own connection to the log's
    // server, race for every record: each is appended to `shouted` once and acknowledged once,
    // the committed offset passes them all, and both hosts acknowledge some.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pool_of_runners_commits_each_record_once() {
        const NOTES_HANDED: usize = 24;
        let locket = Locket::new().await;
        let mut offsets = BTreeSet::new();
        for index in 0..NOTES_HANDED {
            offsets.insert(locket.note(&format!("page-{index}"), "a", Vec::new()).await);
        }
        let pool = [
            locket.runner(&locket.runner, 4).await,
            locket.runner(&locket.store, 4).await,
        ];
        let mut running = locket.supervisor();
        for runner in pool {
            running.spawn(Arc::new(runner));
        }
        let mut shouted = locket.shouted().await;
        let mut positions = locket.positions().await;
        let newest = *offsets.last().expect("a note");
        let what = "every note acknowledged";
        let acknowledged = reached(&mut positions, what, |positions| {
            positions.committed(NOTES) > newest
        });
        tokio::select! {
            _ = acknowledged => {}
            ended = running.run() => panic!("the runners ended before {what}: {ended:?}"),
        }
        let what = "every note shouted";
        let records = reached(&mut shouted, what, |records| records.len() >= NOTES_HANDED).await;
        let keys: BTreeSet<&[u8]> = records
            .iter()
            .map(|record| record.payload.key.as_slice())
            .collect();
        assert_eq!((records.len(), keys.len()), (NOTES_HANDED, NOTES_HANDED));
        let acknowledgements = {
            let topic = records::topic(&APP.parse().expect("a name"), POSITION);
            let fold = locket
                .runner
                .log
                .fold_on(topic, Vec::<Record<Position>>::push)
                .await;
            fold.expect("the fold").borrow().clone()
        };
        assert_eq!(acknowledgements.len(), NOTES_HANDED);
        let authors: BTreeSet<_> = acknowledgements
            .iter()
            .map(|record| record.author)
            .collect();
        let hosts = [&locket.runner, &locket.store].map(|peer| peer.endpoint.id());
        assert_eq!(authors, BTreeSet::from(hosts));
        running.shutdown().await;
    }

    // Each blob the app's records name is held by the running host until the store host holds
    // it; the store host keeps the blobs of each key's newest entry of the apps a `Load` names,
    // so a key's newer entry releases the blob its older one named.
    #[tokio::test(flavor = "multi_thread")]
    async fn superseded_keys_blob_is_released_by_the_store_host() {
        let locket = Locket::new().await;
        let load = Load {
            apps: BTreeSet::from([APP.parse().expect("a name")]),
            failed: BTreeMap::new(),
        };
        record(&locket.runner.log, locket.runner.id(), &load)
            .await
            .expect("the load is recorded");
        let keeper = Keeper::new(locket.store.store.clone(), &locket.store.log);
        let mut running = locket.supervisor();
        running.spawn(keeper.await.expect("the keeper"));
        let runner = locket.runner(&locket.runner, 1).await;
        let produced = runner.prefix.clone();
        running.spawn(Arc::new(runner));

        let mut copies = Vec::new();
        for (value, text) in [("a", "the first page"), ("b", "the second page")] {
            let held = locket.runner.store.add_slice(text).temp_tag().await;
            let held = held.expect("the blob is added");
            locket.note("page", value, vec![held.hash()]).await;
            let copy = Hash::new(text.to_ascii_uppercase());
            let kept = BTreeSet::from([copy]);
            let what = format!("the store host keeping the copy of `{text}` alone");
            tags_become(&locket.store.store, &KEPT, &kept, &what).await;
            let what = "the running host releasing what it produced";
            tags_become(&locket.runner.store, &produced, &BTreeSet::new(), what).await;
            copies.push(copy);
        }
        assert_ne!(copies[0], copies[1]);
        running.shutdown().await;
    }

    /// Sends `GET /` to the gateway at `https` for `domain` over TLS trusting `roots`, and returns
    /// the status and the body; none while the gateway has no certificate for `domain` yet.
    async fn get(
        https: std::net::SocketAddr,
        roots: &rustls::RootCertStore,
        domain: &str,
    ) -> Option<(http::StatusCode, String)> {
        use http_body_util::BodyExt as _;

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS")
            .with_root_certificates(roots.clone())
            .with_no_client_auth();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config));
        let tcp = tokio::net::TcpStream::connect(https)
            .await
            .expect("a connection");
        let name = rustls::pki_types::ServerName::try_from(domain.to_owned()).expect("a name");
        let tls = tls.connect(name, tcp).await.ok()?;
        let io = hyper_util::rt::TokioIo::new(tls);
        let (mut sender, driver) = hyper::client::conn::http1::handshake(io)
            .await
            .expect("an HTTP connection");
        tokio::spawn(driver);
        let request = http::Request::get("/")
            .header(http::header::HOST, domain)
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .expect("a request");
        let response = sender.send_request(request).await.expect("a response");
        let status = response.status();
        let body = response.into_body().collect().await.expect("a body");
        Some((
            status,
            String::from_utf8_lossy(&body.to_bytes()).into_owned(),
        ))
    }

    // The template's component, named by a host's process configuration with a domain, answers
    // HTTPS at that domain through the gateway, which forwards to the host's origin over iroh;
    // an app whose component fails to load answers its domain 503 with why, and is the one its
    // `Load` names.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_template_answers_its_domain_through_the_gateway() {
        const SITE: &str = "site.example.org";
        const BROKEN: &str = "broken.example.org";
        let lookup = MemoryLookup::new();
        let bind = |seed: u8| {
            let lookup = lookup.clone();
            async move {
                let endpoint = Endpoint::builder(presets::Minimal)
                    .secret_key(SecretKey::from_bytes(&[seed; 32]))
                    .relay_mode(RelayMode::Disabled)
                    .clear_ip_transports()
                    .bind_addr("127.0.0.1:0")
                    .expect("a loopback address")
                    .address_lookup(lookup.clone())
                    .bind()
                    .await
                    .expect("an endpoint");
                lookup.add_endpoint_info(endpoint.addr());
                endpoint
            }
        };
        let (edge, host) = (bind(1).await, bind(2).await);
        let name = |text: &str| text.parse::<Name>().expect("a name");
        let app = |component: &str, domain: &str| process::App {
            component: component.into(),
            domain: Some(domain.to_owned()),
        };
        let apps = BTreeMap::from([
            (name(APP), app(COMPONENT, SITE)),
            (name("broken"), app("/nonexistent/component.wasm", BROKEN)),
        ]);
        let engine = app::Apps::new().expect("the runtime");
        let loaded = load(&engine, &apps);
        let failed: Vec<&str> = loaded.load.failed.keys().map(Name::as_str).collect();
        assert_eq!(failed, ["broken"]);
        let edge_id = edge.id();
        let origin = gateway::Origin::new(loaded.domains, move |id| *id == edge_id);
        let _router = Router::builder(host.clone())
            .accept(gateway::ALPN, origin)
            .spawn();

        let id = |endpoint: &Endpoint| endpoint.id().to_string().parse().expect("a host's id");
        let route = |app: &str| process::Route {
            app: app.to_owned(),
            hosts: vec![name("host")],
        };
        let served = process::Gateway {
            hosts: BTreeMap::from([(name("edge"), id(&edge)), (name("host"), id(&host))]),
            routes: BTreeMap::from([
                (SITE.to_owned(), route(APP)),
                (BROKEN.to_owned(), route("broken")),
            ]),
            listeners: BTreeMap::new(),
        };
        let own = gateway::Origin::new(BTreeMap::new(), |_| false);
        let (front, roots) = gateway::Gateway::with_test_ca(edge, &served, own).expect("a gateway");
        let mut bound = BTreeMap::new();
        for port in front.ports() {
            let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("a socket");
            bound.insert(port, socket);
        }
        let https = bound[&443].local_addr().expect("an address");
        let serving = tokio::spawn(front.serve(bound));

        let answered = |domain: &'static str| {
            let roots = roots.clone();
            async move {
                loop {
                    if let Some(answer) = get(https, &roots, domain).await {
                        return answer;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        };
        let (status, body) = tokio::time::timeout(WAIT, answered(SITE))
            .await
            .expect("the site answers");
        assert_eq!(status, http::StatusCode::OK, "{body}");
        assert!(body.contains("<title>app-template</title>"), "{body}");
        let (status, body) = tokio::time::timeout(WAIT, answered(BROKEN))
            .await
            .expect("the broken app answers");
        assert_eq!(status, http::StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(body.starts_with("app `broken` failed to load: "), "{body}");
        serving.abort();
    }
}
