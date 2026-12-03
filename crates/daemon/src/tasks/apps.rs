//! The apps a host runs: [`load`], each app of its process configuration compiled, its domain's
//! handler and its failures; [`Runner`], an app handed each record of its inputs; and [`Keeper`],
//! beside a store host's blob store, keeping each blob the apps' topics name.
//!
//! An app that fails to load answers its domain `503` with why, and the host records each such
//! app in its [`Load`] as its process starts, so `status` shows it; the process runs on.
//!
//! A runner hands its app its inputs' records in offset order, each in a new instance, a failure
//! or a retry again after a backoff, then commits the app's outputs and its [`Position`] on the
//! record's input in one batch. A blob an output names is held under
//! [`PRODUCED`] in the running host's store, tagged before the commit, until a store host holds
//! it; the runner hands the next record once one does. Every store host tags under [`KEPT`] the
//! blobs of each key's newest entry ([`Changelog::blobs`]) and fetches them from the entry's
//! author, so a superseded entry's blobs are released.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use app::{App, Context, Entry, Handled, Output, State};
use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use futures_util::future::{BoxFuture, FutureExt as _, select_ok};
use identity::{EndpointId, Host, Id, Name, Report};
use iroh_blobs::{Hash, HashAndFormat};
use log::{Batch, Log, Offset, Record, Writer};
use object::{Prefix, Store};
use protocol::Folds;
use protocol::app::{self as records, Changelog, Load, Loads, Position, Positions};
use protocol::process;
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::install;

/// The prefix of the blobs an app's outputs name that no store host holds yet, on the host that
/// produced them.
const PRODUCED: Prefix = Prefix::from_static("produced");

/// The prefix of the blobs a store host keeps for the apps.
const KEPT: Prefix = Prefix::from_static("app");

/// The longest wait before an app is handed a record again.
const LONGEST: Duration = Duration::from_hours(1);

/// The interval at which a store host that is this host is asked whether it keeps a blob.
const KEEPS: Duration = Duration::from_secs(1);

/// Returns the waits after each failure: from `first`, doubling up to [`LONGEST`], without end.
fn waits(first: Duration) -> ExponentialBackoff {
    ExponentialBuilder::new()
        .with_min_delay(first)
        .with_max_delay(LONGEST)
        .without_max_times()
        .build()
}

/// The apps a host runs, loaded: the handler of each one's domain, each one with inputs that
/// loaded with them, and the [`Load`] that records which failed.
#[derive(Default)]
pub(crate) struct Loaded {
    /// The handler of each app's domain: the app's, or one answering `503` with why it failed.
    pub(crate) domains: BTreeMap<String, gateway::Handler>,
    /// Each app with inputs that loaded, with its inputs.
    pub(crate) handed: Vec<(App, Vec<String>)>,
    /// Each app that failed to load, with why.
    pub(crate) load: Load,
}

/// Loads each app of `apps`, a host's process configuration's, in `engine`.
///
/// An app fails to load when its component fails to compile or link, when it states a domain and
/// exports no `wasi:http/handler`, and when it states inputs and exports no
/// `locket:app/handler`.
pub(crate) fn load(engine: &app::Apps, apps: &BTreeMap<Name, process::App>) -> Loaded {
    let mut loaded = Loaded::default();
    for (name, declared) in apps {
        let app = engine
            .load(name.clone(), &declared.component)
            .map_err(|error| Report::new(&error).to_string())
            .and_then(|app| {
                if declared.domain.is_some() && !app.serves() {
                    return Err(String::from(
                        "exports no `wasi:http/handler`, which its domain needs",
                    ));
                }
                if !declared.inputs.is_empty() && !app.handles() {
                    return Err(String::from(
                        "exports no `locket:app/handler`, which its inputs need",
                    ));
                }
                Ok(app)
            });
        let handler = match app {
            Ok(app) => {
                if !declared.inputs.is_empty() {
                    loaded.handed.push((app.clone(), declared.inputs.clone()));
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
/// names no failure.
///
/// # Errors
///
/// The fold of `load` failing, and the log refusing or failing to answer the append.
pub(crate) async fn record(log: &Log, host: Id<Host>, load: &Load) -> Result<()> {
    let loads = log.fold(Loads::insert).await?;
    let same = (loads.borrow().of(host)).map_or(load.failed.is_empty(), |newest| newest == load);
    if same {
        return Ok(());
    }
    log.writer().commit(Batch::new().put(load)).await?;
    Ok(())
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
}

/// An app's state as the host has folded it: its topics' changelogs.
#[derive(Debug)]
struct Folded(watch::Receiver<BTreeMap<String, Changelog>>);

impl State for Folded {
    fn get(&self, topic: &str, key: &[u8]) -> Option<Record<Entry>> {
        self.0.borrow().get(topic)?.get(key).cloned()
    }
}

/// The records of an app's inputs not yet handled, by topic and offset.
type Queue = BTreeMap<String, BTreeMap<Offset, Record<Entry>>>;

/// An app a host runs: handed each record of its inputs, its outputs committed.
pub(crate) struct Runner {
    app: App,
    host: Id<Host>,
    writer: Writer,
    store: Store,
    folds: Folds,
    positions: watch::Receiver<Positions>,
    state: Changelogs,
    queue: watch::Sender<Queue>,
    /// The inputs' folds, which fill the queue while held.
    _inputs: Vec<watch::Receiver<()>>,
    produced: BTreeSet<Hash>,
    first: Duration,
}

impl Runner {
    /// Returns the runner of `app` on `host`, handed the records of `inputs`, each an app's topic,
    /// after its position on each, with `store` holding the blobs it produces; each failed call
    /// is tried again after a backoff from `first`.
    ///
    /// # Errors
    ///
    /// A fold of `log` failing, and the store failing to list or set its tags.
    pub(crate) async fn new(
        app: App,
        inputs: &[String],
        log: &Log,
        store: Store,
        folds: Folds,
        host: Id<Host>,
        first: Duration,
    ) -> Result<Self> {
        let positions = log.fold(Positions::insert).await?;
        let mut state = Changelogs::new(log);
        let topics: Vec<String> = {
            let positions = positions.borrow();
            positions.topics_of(app.name()).map(str::to_owned).collect()
        };
        for topic in &topics {
            state.follow(topic).await?;
        }
        let queue = watch::Sender::new(Queue::new());
        let mut followed = Vec::new();
        for input in inputs {
            let floor = positions.borrow().handled(app.name(), input);
            let (queue, name) = (queue.clone(), input.clone());
            let insert = move |(): &mut (), record: Record<Entry>| {
                if floor.is_none_or(|floor| record.offset > floor) {
                    queue.send_modify(|queue| {
                        let records = queue.entry(name.clone()).or_default();
                        records.insert(record.offset, record);
                    });
                }
            };
            followed.push(log.fold_on(input.clone(), insert).await?);
        }
        let mut runner = Runner {
            app,
            host,
            writer: log.writer(),
            store,
            folds,
            positions,
            state,
            queue,
            _inputs: followed,
            produced: BTreeSet::new(),
            first,
        };
        runner.produced = runner.pending().await?;
        Ok(runner)
    }

    /// Returns the blobs held under [`PRODUCED`] that a key's newest entry of the app's topics
    /// still names, setting the tags to them: those a crash left held before or after their
    /// commit.
    async fn pending(&self) -> Result<BTreeSet<Hash>> {
        let held: BTreeSet<Hash> = (self.store.tagged(&PRODUCED).await?)
            .into_iter()
            .map(|content| content.hash)
            .collect();
        let named: BTreeSet<Hash> = {
            let changelogs = self.state.value.borrow();
            let blobs = changelogs.values().flat_map(Changelog::blobs);
            blobs.map(|(blob, _)| blob).collect()
        };
        let pending: BTreeSet<Hash> = held.intersection(&named).copied().collect();
        self.hold(&pending).await?;
        Ok(pending)
    }

    /// Hands each record of the app's inputs in turn, until a fold ends.
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(mut self) -> Result<Infallible> {
        for blob in self.produced.clone() {
            self.kept(blob).await?;
        }
        loop {
            let (input, record) = self.next().await?;
            self.handle(&input, &record).await?;
        }
    }

    /// Returns the unhandled record of the lowest offset of any input, once there is one.
    ///
    /// # Errors
    ///
    /// The inputs' folds ending.
    async fn next(&mut self) -> Result<(String, Record<Entry>)> {
        let mut queue = self.queue.subscribe();
        let queue = queue.wait_for(|queue| queue.values().any(|records| !records.is_empty()));
        let queue = queue.await.context("log stream ended")?;
        let next = queue.iter().filter_map(|(input, records)| {
            let (_, record) = records.first_key_value()?;
            Some((input, record))
        });
        let (input, record) = next
            .min_by_key(|(_, record)| record.offset)
            .expect("a record waits");
        Ok((input.clone(), record.clone()))
    }

    /// Hands `record` of `input` to the app until it is done or rejects it, waiting a backoff after
    /// each failure or retry, and commits what it answered.
    ///
    /// # Errors
    ///
    /// A fold ending.
    async fn handle(&mut self, input: &str, record: &Record<Entry>) -> Result<()> {
        let mut waits = waits(self.first);
        let app = self.app.name().clone();
        loop {
            let why = match self.call(input, record).await {
                Ok(Handled::Done { outputs, added }) => {
                    match self.commit(input, record, &outputs).await {
                        Ok(()) => {
                            drop(added);
                            return self.release(&outputs).await;
                        }
                        Err(error) => format!("{error:#}"),
                    }
                }
                Ok(Handled::Reject(why)) => {
                    warn!(%app, %input, offset = %record.offset, %why, "app rejected record");
                    match self.commit(input, record, &[]).await {
                        Ok(()) => return Ok(()),
                        Err(error) => format!("{error:#}"),
                    }
                }
                Ok(Handled::Retry(why)) => why,
                Err(error) => format!("{error:#}"),
            };
            let wait = waits.next().expect("the backoff has no limit");
            warn!(%app, %input, offset = %record.offset, %why, ?wait, "handing record to app again");
            tokio::time::sleep(wait).await;
        }
    }

    /// Hands `record` of `input` to the app in a new instance.
    ///
    /// # Errors
    ///
    /// Those of [`App::handle_record`].
    async fn call(&self, input: &str, record: &Record<Entry>) -> Result<Handled> {
        let providers = {
            let folds = self.folds.borrow();
            let declared = folds.declaration().map(install::providers);
            let mut providers = declared.unwrap_or_default();
            providers.push(record.author);
            providers
        };
        let context = Context {
            state: Arc::new(Folded(self.state.subscribe())),
            store: self.store.clone(),
            providers,
        };
        let handled = self.app.handle_record(input, record, context).await;
        handled.with_context(|| format!("app `{}` failed to handle a record", self.app.name()))
    }

    /// Commits `outputs`, each on the app's topic it names, and the app's position on `input` at
    /// `record`, in one batch, once the blobs the outputs name are tagged as produced; and returns
    /// once the state folds each output and the queue holds `record` no longer.
    ///
    /// # Errors
    ///
    /// The store failing to tag, the log failing to answer the commit or refusing it, and a fold
    /// failing or outlasting [`log::ANSWER`].
    async fn commit(
        &mut self,
        input: &str,
        record: &Record<Entry>,
        outputs: &[Output],
    ) -> Result<()> {
        let app = self.app.name().clone();
        let topics: BTreeSet<String> = outputs
            .iter()
            .map(|output| records::topic(&app, &output.name))
            .collect();
        for topic in &topics {
            self.state.follow(topic).await?;
        }
        let blobs = outputs.iter().flat_map(|output| output.entry.blobs.iter());
        self.produced.extend(blobs);
        self.hold(&self.produced).await?;
        let mut batch = Batch::new();
        for output in outputs {
            batch.put_on(records::topic(&app, &output.name), &output.entry);
        }
        let position = Position {
            app: app.clone(),
            input: input.to_owned(),
            handled: record.offset,
            topics,
        };
        batch.put(&position);
        let committed = self.writer.commit(&batch).await;
        let start = match committed {
            Ok(offsets) => Some(offsets.start),
            Err(error) => {
                let handled = self.positions.borrow().handled(&app, input);
                if handled.is_none_or(|handled| handled < record.offset) {
                    return Err(error).context("failed to commit an app's outputs");
                }
                debug!(%app, %input, "found commit of unanswered append");
                None
            }
        };
        let folded = |changelogs: &BTreeMap<String, Changelog>| {
            outputs.iter().enumerate().all(|(index, output)| {
                let topic = records::topic(&app, &output.name);
                let newest = changelogs.get(&topic).and_then(Changelog::newest);
                let index = u64::try_from(index).expect("a batch holds fewer than 2^64 records");
                match start {
                    Some(start) => newest >= Some(Offset::from(u64::from(start) + index)),
                    None => newest.is_some(),
                }
            })
        };
        let mut state = self.state.subscribe();
        tokio::time::timeout(log::ANSWER, state.wait_for(folded))
            .await
            .context("timed out waiting for the app's outputs to be folded")?
            .context("log stream ended")?;
        self.queue.send_modify(|queue| {
            if let Some(records) = queue.get_mut(input) {
                records.retain(|offset, _| *offset > record.offset);
            }
        });
        info!(%app, %input, offset = %record.offset, outputs = outputs.len(), "handled record");
        Ok(())
    }

    /// Returns once a store host holds each blob `outputs` name, releasing each from
    /// [`PRODUCED`].
    ///
    /// # Errors
    ///
    /// The store failing to set its tags.
    async fn release(&mut self, outputs: &[Output]) -> Result<()> {
        let blobs: BTreeSet<Hash> = outputs
            .iter()
            .flat_map(|output| output.entry.blobs.iter().copied())
            .collect();
        for blob in blobs {
            self.kept(blob).await?;
        }
        Ok(())
    }

    /// Returns once a store host holds `blob`, then releases it from [`PRODUCED`].
    ///
    /// # Errors
    ///
    /// The store failing to set its tags.
    async fn kept(&mut self, blob: Hash) -> Result<()> {
        loop {
            let stores = {
                let folds = self.folds.borrow();
                folds.declaration().map(|declaration| {
                    let topology = declaration.payload.topology();
                    let stores = topology.roles().store();
                    let ids = stores.filter_map(|name| topology.hosts().get(name).copied());
                    ids.collect::<Vec<Id<Host>>>()
                })
            };
            let stores = stores.unwrap_or_default();
            if stores.is_empty() {
                self.folds.changed().await.context("log stream ended")?;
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
        self.produced.remove(&blob);
        self.hold(&self.produced).await
    }

    /// Returns once `store`, a store host, holds `blob`: kept under [`KEPT`] where it is this
    /// host, whose store holds what it produced, and whole as iroh-blobs observes it elsewhere,
    /// where a store host with a bucket reads an evicted blob through from it before it answers.
    fn holds(&self, store: Id<Host>, blob: Hash) -> BoxFuture<'_, Result<()>> {
        if store == self.host {
            return async move {
                let kept = HashAndFormat::raw(blob);
                while !self.store.tagged(&KEPT).await?.contains(&kept) {
                    tokio::time::sleep(KEEPS).await;
                }
                Ok(())
            }
            .boxed();
        }
        let peer = EndpointId::from(store);
        let held = self.store.await_completion(HashAndFormat::raw(blob), peer);
        held.map(|held| held.map_err(anyhow::Error::from)).boxed()
    }

    /// Makes the tags under [`PRODUCED`] exactly `blobs`.
    ///
    /// # Errors
    ///
    /// The store failing to set its tags.
    async fn hold(&self, blobs: &BTreeSet<Hash>) -> Result<()> {
        let contents = blobs.iter().copied().map(HashAndFormat::raw);
        self.store.tag(&PRODUCED, contents).await?;
        Ok(())
    }
}

/// Beside a store host's blob store: the apps' topics folded, and the blobs each key's newest
/// entry names kept under [`KEPT`] and fetched from the entry's author.
pub(crate) struct Keeper {
    store: Store,
    positions: watch::Receiver<Positions>,
    state: Changelogs,
    folds: Folds,
    first: Duration,
}

impl Keeper {
    /// Returns the keeper of `store`, folding the apps' topics of `log`; a failed reconcile is
    /// tried again after a backoff from `first`.
    ///
    /// # Errors
    ///
    /// The fold of `position` failing.
    pub(crate) async fn new(
        store: Store,
        log: &Log,
        folds: Folds,
        first: Duration,
    ) -> Result<Self> {
        Ok(Keeper {
            store,
            positions: log.fold(Positions::insert).await?,
            state: Changelogs::new(log),
            folds,
            first,
        })
    }

    /// Keeps the apps' blobs as their topics change, until a fold ends.
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(mut self) -> Result<Infallible> {
        let mut state = self.state.subscribe();
        let mut waits = waits(self.first);
        loop {
            match self.reconcile().await {
                Ok(()) => {
                    waits = self::waits(self.first);
                    tokio::select! {
                        changed = self.positions.changed() => changed.context("log stream ended")?,
                        changed = state.changed() => changed.context("log stream ended")?,
                    }
                }
                Err(error) => {
                    let wait = waits.next().expect("the backoff has no limit");
                    warn!(error = %format_args!("{error:#}"), ?wait, "failed to keep apps' blobs");
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }

    /// Follows every app's topic, tags exactly the blobs their keys' newest entries name, and
    /// fetches each the store lacks from its entry's author, then the locket's providers.
    ///
    /// # Errors
    ///
    /// A topic's fold failing, the store failing to tag, and the first blob that failed to fetch.
    async fn reconcile(&mut self) -> Result<()> {
        let topics: Vec<String> = self
            .positions
            .borrow()
            .topics()
            .map(str::to_owned)
            .collect();
        for topic in &topics {
            self.state.follow(topic).await?;
        }
        let kept: BTreeMap<Hash, EndpointId> = {
            let changelogs = self.state.value.borrow();
            changelogs.values().flat_map(Changelog::blobs).collect()
        };
        let contents = kept.keys().copied().map(HashAndFormat::raw);
        self.store.tag(&KEPT, contents).await?;
        let providers = {
            let folds = self.folds.borrow();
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

    /// The app template's component, as the flake built it.
    const COMPONENT: &str = env!("LOCKET_TEMPLATE_COMPONENT");

    /// The topic the app is handed.
    const FEED: &str = "feed/items";

    /// The topic the template counts each key on, as app `site`.
    const SEEN: &str = "site/seen";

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

    /// A locket of two hosts over one log: `runner`, which runs the template as app `site`, and
    /// `store`, its store host, which the newest `Declaration` names.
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

        /// Returns the runner of the template as app `site` on `runner`, handed `feed/items`.
        async fn runner(&self) -> Runner {
            let apps = app::Apps::new().expect("the engine");
            let site = apps.load("site".parse().expect("a name"), Path::new(COMPONENT));
            let site = site.expect("the template loads");
            let host = self.runner.id();
            let inputs = [FEED.to_owned()];
            let log = &self.runner.log;
            let store = self.runner.store.clone();
            let folds = self.folds.clone();
            let first = Duration::from_millis(10);
            let runner = Runner::new(site, &inputs, log, store, folds, host, first).await;
            runner.expect("the runner")
        }

        /// Commits the record of `key` holding `value` and naming `blobs` on `feed/items`.
        async fn feed(&self, key: &str, value: &str, blobs: Vec<Hash>) -> Offset {
            let entry = Entry {
                key: key.as_bytes().to_vec(),
                value: Some(value.as_bytes().to_vec()),
                blobs,
            };
            let mut batch = Batch::new();
            batch.put_on(FEED, &entry);
            let committed = self.runner.log.writer().commit(&batch).await;
            committed.expect("the record is committed").start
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

    /// Returns the value of `key` in `seen`.
    fn count(seen: &Changelog, key: &str) -> Option<Vec<u8>> {
        seen.get(key.as_bytes())?.payload.value.clone()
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

    // A host crashes between handing a record and committing what the app answered: nothing of
    // the call is in the log, so the next process hands the record again and commits it once,
    // and the count the app keeps in its state goes on from there.
    #[tokio::test(flavor = "multi_thread")]
    async fn record_handed_before_a_crash_is_handed_again_and_committed_once() {
        let locket = Locket::new().await;
        let first = locket.feed("page", "a", Vec::new()).await;
        let mut crashed = locket.runner().await;
        let (input, record) = crashed.next().await.expect("a record");
        assert_eq!((input.as_str(), record.offset), (FEED, first));
        let answered = crashed.call(&input, &record).await.expect("an answer");
        assert!(matches!(answered, Handled::Done { .. }), "{answered:?}");
        drop((answered, crashed));

        let log = &locket.runner.log;
        let mut positions = log.fold(Positions::insert).await.expect("the fold");
        let site: Name = "site".parse().expect("a name");
        assert_eq!(positions.borrow().handled(&site, FEED), None);
        let running = tokio::spawn(locket.runner().await.run());
        let insert = |seen: &mut Changelog, record| seen.insert(record);
        let mut seen = log.fold_on(SEEN, insert).await.expect("the fold");
        let counted = reached(&mut seen, "the record counted", |seen| {
            count(seen, "page").is_some()
        })
        .await;
        assert_eq!(count(&counted, "page"), Some(b"1".to_vec()));
        let what = "the position at the record";
        reached(&mut positions, what, |positions| {
            positions.handled(&site, FEED) == Some(first)
        })
        .await;

        locket.feed("page", "b", Vec::new()).await;
        let what = "the next record counted";
        reached(&mut seen, what, |seen| {
            count(seen, "page") == Some(b"2".to_vec())
        })
        .await;
        running.abort();
    }

    // Each blob the app's outputs name is held by the running host until the store host holds
    // it; the store host keeps the blobs of each key's newest entry, so a key's newer entry
    // releases the blob its older one named.
    #[tokio::test(flavor = "multi_thread")]
    async fn superseded_keys_blob_is_released_by_the_store_host() {
        let locket = Locket::new().await;
        let keeper = Keeper::new(
            locket.store.store.clone(),
            &locket.store.log,
            locket.folds.clone(),
            Duration::from_millis(10),
        );
        let keeping = tokio::spawn(keeper.await.expect("the keeper").run());
        let running = tokio::spawn(locket.runner().await.run());

        let mut copies = Vec::new();
        for (value, text) in [("a", "the first page"), ("b", "the second page")] {
            let held = locket.runner.store.add_slice(text).temp_tag().await;
            let held = held.expect("the blob is added");
            locket.feed("page", value, vec![held.hash()]).await;
            let copy = Hash::new(text.to_ascii_uppercase());
            let kept = BTreeSet::from([copy]);
            let what = format!("the store host keeping the copy of `{text}` alone");
            tags_become(&locket.store.store, &KEPT, &kept, &what).await;
            let what = "the running host releasing what it produced";
            tags_become(&locket.runner.store, &PRODUCED, &BTreeSet::new(), what).await;
            copies.push(copy);
        }
        assert_ne!(copies[0], copies[1]);
        running.abort();
        keeping.abort();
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
            inputs: Vec::new(),
        };
        let apps = BTreeMap::from([
            (name("site"), app(COMPONENT, SITE)),
            (name("broken"), app("/nonexistent/component.wasm", BROKEN)),
        ]);
        let engine = app::Apps::new().expect("the runtime");
        let loaded = load(&engine, &apps);
        let failed: Vec<&str> = loaded.load.failed.keys().map(Name::as_str).collect();
        assert_eq!(failed, ["broken"]);
        assert!(loaded.handed.is_empty());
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
                (SITE.to_owned(), route("site")),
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
