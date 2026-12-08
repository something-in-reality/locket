//! `log` as the native component of the kernel on every host: the client everywhere, the store
//! on the store hosts, `locket:keyvalue` and `locket:messaging` for each component that imports
//! them, and delivery to watchers and consumers.
//!
//! The store hosts are the declaration's `stores`; a host among them opens its [`Server`] and
//! applies the declaration's members and topics to it. The host's one [`Log`] follows the
//! declaration: its store hosts, and its own server where it has one. Every request between
//! hosts, a client's and Raft's alike, is a [`locket::log::Request`] from `log` to `log`, through
//! the kernel. A store host admits an append or a read by the author's grant, where the author is
//! the component the requesting host's `log` names and the host the request came from.
//!
//! A bucket is a topic. An import is linked with what its importer's grant states, and every use
//! of a topic outside it is `access-denied`, or `permission-denied` for a message; every event an
//! import appends is its importer's.

mod bindings;
mod delivery;
mod keyvalue;
mod messaging;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use kernel::{Kernel, Message, Native, State};
use locket::declaration::{self, Declaration, Use};
use locket::native::{LOG, Request as _};
use locket::{Placement, Principal};
use tokio::sync::watch;
use wasmtime::component::{HasData, Linker, ResourceTable};

use crate::server::{DEADLINE, Inner};
use crate::{Admit, Configuration, Error, Keep, Log, Peers, Put, Server, Topic};

/// The most keys `list-keys` answers, and the most events one read of a topic takes.
const PAGE: usize = 256;

/// The native component `log` on one host. Clones share the component.
#[derive(Clone)]
pub struct Component {
    shared: Arc<Shared>,
}

/// What the component holds, and its tasks reach.
struct Shared {
    host: String,
    dir: PathBuf,
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
    kernel: Arc<OnceLock<Kernel>>,
    declaration: watch::Sender<Option<Arc<Declaration>>>,
    /// The store hosts, as the newest declaration lists them.
    stores: watch::Sender<Configuration>,
    /// Whether this host was told the locket's first declaration, which begins a new log.
    first: AtomicBool,
    /// This host's server, while it is open.
    local: watch::Sender<Weak<Inner>>,
    /// The log as this host reaches it, following `stores` and `local`.
    log: Log,
    server: Mutex<Option<Arc<Server>>>,
    deliveries: Mutex<delivery::Deliveries>,
    /// Held while a declaration is applied.
    applying: tokio::sync::Mutex<()>,
}

impl Component {
    /// Opens the store under `dir` where this host is a store host of the declaration it is
    /// told, and the client everywhere; stamps events with the time `now` returns, in
    /// milliseconds since the Unix epoch.
    pub fn new(
        host: &str,
        dir: PathBuf,
        now: impl Fn() -> u64 + Send + Sync + 'static,
    ) -> Component {
        let kernel = Arc::new(OnceLock::new());
        let stores = watch::Sender::new(Configuration::default());
        let local = watch::Sender::new(Weak::new());
        let wire = Arc::new(Wire(kernel.clone()));
        let log = Log::following(host, stores.subscribe(), wire, local.subscribe());
        Component {
            shared: Arc::new(Shared {
                host: host.to_owned(),
                dir,
                now: Arc::new(now),
                kernel,
                declaration: watch::Sender::new(None),
                stores,
                first: AtomicBool::new(false),
                local,
                log,
                server: Mutex::default(),
                deliveries: Mutex::default(),
                applying: tokio::sync::Mutex::default(),
            }),
        }
    }

    /// Returns this host's client of the log, which follows each declaration the component is
    /// told: its store hosts, and this host's own store where it is one.
    #[must_use]
    pub fn log(&self) -> Log {
        self.shared.log.clone()
    }
}

impl fmt::Debug for Component {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Component")
            .field("host", &self.shared.host)
            .field("dir", &self.shared.dir)
            .finish_non_exhaustive()
    }
}

impl Native for Component {
    fn name(&self) -> &str {
        LOG
    }

    fn start(&self, kernel: Kernel) {
        drop(self.shared.kernel.set(kernel));
    }

    fn link(
        &self,
        linker: &mut Linker<State>,
        importer: &Placement,
        declaration: &Declaration,
    ) -> wasmtime::Result<()> {
        bindings::Served::add_to_linker::<State, Table>(linker, State::table)?;
        let grants = declaration.components.get(&importer.component);
        let grants = grants.map(|component| component.grants.topics.clone());
        let access = Access {
            author: importer.component.clone(),
            grants: Arc::new(grants.unwrap_or_default()),
            log: self.shared.log.clone(),
        };
        // `open` and `send` are linked again for this importer: what they make or append is the
        // importer's.
        linker.allow_shadowing(true);
        let linked =
            keyvalue::open(linker, access.clone()).and_then(|()| messaging::send(linker, access));
        linker.allow_shadowing(false);
        linked
    }

    fn handle(
        &self,
        principal: Principal,
        request: Message,
    ) -> BoxFuture<'static, locket::Result<Message>> {
        let shared = self.shared.clone();
        Box::pin(async move {
            let Principal::Component(Placement { host, .. }) = principal else {
                return Err(locket::Error::Reject("`log` answers a host's `log`".into()));
            };
            let locket::log::Request(request) = locket::decode(&request.bytes)?;
            let store = shared.store().await;
            let store = store.ok_or_else(|| locket::Error::Retry("no store here".into()))?;
            Ok(Message::of(&store.handle(&host, request).await))
        })
    }

    fn apply(&self, declaration: Arc<Declaration>) {
        if declaration.serial == 1 {
            self.shared.first.store(true, Ordering::Relaxed);
        }
        self.shared.stores.send_replace(Configuration {
            members: declaration
                .stores()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            ..Configuration::default()
        });
        self.shared.declaration.send_replace(Some(declaration));
        tokio::spawn(self.shared.clone().converge());
    }

    fn events(&self) -> Option<Arc<dyn kernel::Events>> {
        Some(Arc::new(Events {
            log: self.shared.log.clone(),
        }))
    }
}

impl Shared {
    /// Brings the component to the newest declaration: the store where this host is a store
    /// host, the store hosts the client asks, and delivery.
    async fn converge(self: Arc<Self>) {
        let _applying = self.applying.lock().await;
        let declaration = self.declaration.borrow().clone();
        let (Some(declaration), Some(kernel)) = (declaration, self.kernel.get().cloned()) else {
            return;
        };
        let stores: Vec<String> = declaration
            .stores()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let server = if stores.contains(&self.host) {
            self.open().await
        } else {
            lock(&self.server).take();
            None
        };
        self.local.send_replace(
            server
                .as_ref()
                .map_or_else(Weak::new, |server| server.downgrade()),
        );
        lock(&self.deliveries).bring(&declaration, &self.host, &kernel, &self.log);
        let Some(server) = server else { return };
        let configuration = Configuration {
            members: stores,
            topics: kept(&declaration),
            initialise: self.first.load(Ordering::Relaxed),
        };
        if let Err(error) = server.configure(configuration).await
            && !error.is_transient()
        {
            tracing::warn!(host = %self.host, error = %error, "failed to configure log");
        }
    }

    /// Returns this host's store, waiting up to [`DEADLINE`] for it to open where the newest
    /// declaration names this host a store host.
    async fn store(&self) -> Option<Arc<Inner>> {
        let declaration = self.declaration.borrow().clone();
        let named = declaration.is_some_and(|declaration| declaration.stores.contains(&self.host));
        let mut local = self.local.subscribe();
        if named {
            let opened = local.wait_for(|store| store.strong_count() > 0);
            drop(tokio::time::timeout(DEADLINE, opened).await);
        }
        local.borrow().upgrade()
    }

    /// Returns the store of this host, opened where it is not.
    async fn open(&self) -> Option<Arc<Server>> {
        let held = lock(&self.server).clone();
        if held.is_some() {
            return held;
        }
        let now = self.now.clone();
        let admit = Admitted(self.declaration.subscribe());
        let wire = Wire(self.kernel.clone());
        let opened = Server::open(&self.dir, &self.host, wire, admit, move || now());
        match opened.await {
            Ok(server) => {
                let server = Arc::new(server);
                *lock(&self.server) = Some(server.clone());
                Some(server)
            }
            Err(error) => {
                tracing::warn!(host = %self.host, error = %error, "failed to open log store");
                None
            }
        }
    }
}

/// Returns what each topic of `declaration` keeps.
fn kept(declaration: &Declaration) -> BTreeMap<Topic, Keep> {
    let keep = |keep: &declaration::Keep| match *keep {
        declaration::Keep::Every => Keep::Every,
        declaration::Keep::Newest => Keep::Newest,
        declaration::Keep::Period(seconds) => Keep::Period(Duration::from_secs(seconds)),
    };
    let topics = declaration.topics.iter();
    topics
        .filter_map(|(topic, kept)| Some((topic.parse().ok()?, keep(kept))))
        .collect()
}

/// The kernel, once the component is given it, as the log on one host reaches the log on
/// another.
struct Wire(Arc<OnceLock<Kernel>>);

impl Peers for Wire {
    fn request(
        &self,
        host: &str,
        request: Vec<u8>,
    ) -> impl Future<Output = io::Result<Vec<u8>>> + Send {
        let interface = locket::log::Request::INTERFACE;
        let target = self
            .0
            .get()
            .map(|kernel| kernel.export(LOG, LOG, interface, Some(host)));
        async move {
            let target = target.ok_or_else(|| io::Error::other("no kernel yet"))?;
            let target = target.map_err(io::Error::other)?;
            let request = Message::of(&locket::log::Request(request));
            let answer = target.call("request", request).await;
            let answer = answer.map_err(io::Error::other)?;
            locket::decode::<Vec<u8>>(&answer.bytes).map_err(io::Error::other)
        }
    }
}

/// The store host's admission: an author's grant in the declaration it applies.
struct Admitted(watch::Receiver<Option<Arc<Declaration>>>);

impl Admitted {
    /// Returns whether `author` on `host` is granted `topic` in one of the ways `uses` names.
    fn uses(&self, host: &str, author: &str, topic: &Topic, uses: &[Use]) -> bool {
        let declaration = self.0.borrow();
        let Some(declaration) = declaration.as_ref() else {
            return false;
        };
        let placement = Placement {
            component: author.to_owned(),
            host: host.to_owned(),
        };
        uses.iter()
            .any(|&how| declaration.uses(&placement, topic.as_ref(), how))
    }
}

impl Admit for Admitted {
    fn appends(&self, host: &str, author: &str, topic: &Topic) -> bool {
        self.uses(host, author, topic, &[Use::Produce])
    }

    /// Returns whether the author uses the topic at all: an append reads what it is conditional
    /// on, and each use is held to its grant where the author's import is linked.
    fn reads(&self, host: &str, author: &str, topic: &Topic) -> bool {
        let uses = [Use::Read, Use::Watch, Use::Consume, Use::Produce];
        self.uses(host, author, topic, &uses)
    }
}

/// What an importer's resources reach: the importer, its grant, and the log.
#[derive(Clone)]
pub(crate) struct Access {
    author: String,
    grants: Arc<BTreeMap<String, BTreeSet<Use>>>,
    log: Log,
}

impl Access {
    /// Returns whether the grant lets the importer use `topic` so.
    fn uses(&self, topic: &Topic, how: Use) -> bool {
        let uses = self.grants.get(topic.as_ref());
        uses.is_some_and(|uses| uses.contains(&how))
    }

    /// Appends `puts` as the importer's.
    async fn append(&self, puts: Vec<Put>) -> crate::Result<std::ops::Range<crate::Offset>> {
        self.log.append(&self.author, puts).await
    }

    /// Returns the newest event of `key` on `topic`, as the importer reads it.
    async fn newest(&self, topic: &Topic, key: &str) -> crate::Result<Option<crate::Event>> {
        self.log.get(&self.author, topic, key).await
    }
}

/// The bindings' view of an instance's store: its table of resources.
pub(crate) struct Table;

impl HasData for Table {
    type Data<'a> = &'a mut ResourceTable;
}

/// The topics as the kernel and the other native components of this host use them.
struct Events {
    log: Log,
}

impl kernel::Events for Events {
    fn set(
        &self,
        author: &str,
        topic: &str,
        key: Option<&str>,
        value: Option<Vec<u8>>,
    ) -> BoxFuture<'static, locket::Result<()>> {
        let (log, topic) = (self.log.clone(), topic.parse::<Topic>());
        let (author, key) = (author.to_owned(), key.map(str::to_owned));
        Box::pin(async move {
            let put = Put {
                topic: topic.map_err(failure)?,
                key,
                value,
                when: None,
            };
            log.append(&author, vec![put])
                .await
                .map(drop)
                .map_err(failure)
        })
    }

    fn get(
        &self,
        author: &str,
        topic: &str,
        key: Option<&str>,
    ) -> BoxFuture<'static, locket::Result<Option<Vec<u8>>>> {
        let (log, topic) = (self.log.clone(), topic.parse::<Topic>());
        let (author, key) = (author.to_owned(), key.map(str::to_owned));
        Box::pin(async move {
            let topic = topic.map_err(failure)?;
            let newest = match key {
                Some(key) => log.get(&author, &topic, &key).await,
                None => delivery::keyless(&log, &author, &topic).await,
            };
            Ok(newest.map_err(failure)?.and_then(|event| event.value))
        })
    }

    fn watch(
        &self,
        author: &str,
        topic: &str,
    ) -> BoxStream<'static, (Option<String>, Option<Vec<u8>>)> {
        match topic.parse() {
            Ok(topic) => delivery::stream(self.log.clone(), author, topic),
            Err(_) => Box::pin(futures::stream::empty()),
        }
    }
}

/// Returns `error` as the contract's: transient ones may be retried.
fn failure(error: Error) -> locket::Error {
    if error.is_transient() {
        locket::Error::Retry(error.to_string())
    } else {
        locket::Error::Reject(error.to_string())
    }
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
