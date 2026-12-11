//! [`Component`], `log` as a native component of a kernel: the client everywhere, the store on the
//! store hosts, and `locket:keyvalue` for each importer ([`add_to_linker`]); [`tell`] calls a
//! watcher's export.
//!
//! The store hosts are the declaration's `stores`; a host among them opens its server and
//! applies the declaration's members and topics to it. The kernel's log follows the declaration:
//! its store hosts, and its own server where it has one. Every request between kernels, a
//! client's and Raft's alike, is one stream of the protocol [`ALPN`](crate::ALPN) on the
//! kernel's endpoint, to the host the declaration lists; the kernel that accepts it names who
//! opened it ([`Component::serve`]). A store host admits an append or a read by the author's
//! grant in the declaration.
//!
//! A bucket is a topic. An importer's [`Context`] holds its principal and its grant, and every
//! use of a topic outside the grant is `access-denied`; every event an import appends is its
//! importer's.

mod bindings;
pub(crate) mod keyvalue;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use schema::declaration::{Declaration, Use};
use schema::native::LOG;
use schema::{Name, Placement, Principal, TopicName};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;
use wasmtime::component::{Accessor, HasData, Instance, Linker, ResourceTable};
use wasmtime_wasi::HostWallClock;

use crate::event::Configuration;
use crate::server::Server;
use crate::server::{DEADLINE, Inner};
use crate::wire::Hosts;
use crate::{Log, Offset, Put, Record};

use bindings::exports::locket::keyvalue::watcher;

/// The most keys `list-keys` answers.
const PAGE: usize = 256;

/// The native component `log` of one kernel. Clones share the component.
#[derive(Clone)]
pub struct Component {
    shared: Arc<Shared>,
    /// The task that brings the component to each declaration it is told, aborted once the
    /// last clone is dropped.
    _converging: Arc<AbortOnDropHandle<()>>,
}

/// What the component holds, and its tasks reach.
struct Shared {
    /// The host of its kernel; `None` for the operator's.
    host: Option<Name>,
    dir: PathBuf,
    clock: Arc<dyn HostWallClock + Send + Sync>,
    /// The kernel's seed, which a store's id and its Raft node's randomness derive from.
    seed: u64,
    /// The kernel's endpoint, on which the logs of other kernels are reached.
    endpoint: net::Endpoint,
    declaration: watch::Sender<Option<Arc<Declaration>>>,
    /// Whether this host was told the locket's first declaration, which begins a new log.
    first: AtomicBool,
    /// This host's server, while it is open.
    local: watch::Sender<Weak<Inner>>,
    /// The log as `log` reaches it, following `stores` and `local`.
    log: Log,
    server: Mutex<Option<Arc<Server>>>,
}

impl Component {
    /// Returns `log` of the kernel of `host`, `None` for the operator's, which reaches the other
    /// kernels' on `endpoint`, at the ids the declaration it is told lists; opens the store under
    /// `dir` where the declaration names this host a store host; stamps events with `clock`'s
    /// time; and derives a store's id and its Raft node's randomness from `seed`.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn new(
        host: Option<Name>,
        dir: PathBuf,
        endpoint: net::Endpoint,
        clock: Arc<dyn HostWallClock + Send + Sync>,
        seed: u64,
    ) -> Component {
        let declaration = watch::Sender::new(None);
        let local = watch::Sender::new(Weak::new());
        let author = own(host.as_ref());
        let log = Log::following(
            author,
            host.as_ref().map(Name::as_str),
            Hosts::new(endpoint.clone(), declaration.subscribe()),
            local.subscribe(),
        );
        let shared = Arc::new(Shared {
            host,
            dir,
            clock,
            seed,
            endpoint,
            declaration,
            first: AtomicBool::new(false),
            local,
            log,
            server: Mutex::default(),
        });
        let converging = tokio::spawn(converging(
            Arc::downgrade(&shared),
            shared.declaration.subscribe(),
        ));
        Component {
            shared,
            _converging: Arc::new(AbortOnDropHandle::new(converging)),
        }
    }

    /// Returns the log as `author` of this kernel reaches it, following each declaration the
    /// component is told: its store hosts, and this host's own store where it is one.
    #[must_use]
    pub fn log(&self, author: Principal) -> Log {
        self.shared.log.by(author)
    }

    /// Returns whether this host's store is a voter of the log: a member a majority counts.
    /// `false` on a host that keeps no store.
    pub fn votes(&self) -> bool {
        lock(&self.shared.server)
            .as_ref()
            .is_some_and(|server| server.votes())
    }

    /// Closes this host's store, as the host stops: Raft shuts down and the store is closed;
    /// the component answers no further request of its own store.
    pub async fn close(&self) {
        let server = lock(&self.shared.server).take();
        self.shared.local.send_replace(Weak::new());
        if let Some(server) = server {
            server.close().await;
        }
    }

    /// Brings the component to `declaration`: its store hosts and its topics.
    pub fn apply(&self, declaration: &Arc<Declaration>) {
        if declaration.serial == 1 {
            self.shared.first.store(true, Ordering::Relaxed);
        }
        self.shared
            .declaration
            .send_replace(Some(declaration.clone()));
    }

    /// Returns the context of an importer that acts as `author`, granted `grants`: what
    /// [`add_to_linker`]'s host functions reach.
    #[must_use]
    pub fn context(
        &self,
        author: Principal,
        grants: BTreeMap<TopicName, BTreeSet<Use>>,
    ) -> Context {
        Context {
            grants: Arc::new(grants),
            log: self.shared.log.by(author),
        }
    }

    /// Answers the one request `stream` carries, a stream of [`ALPN`](crate::ALPN), with this
    /// host's store: `from` opened it, the `log` of a host or the operator, as the kernel that
    /// accepted it names them. Where this host keeps no store, the stream ends unanswered, as
    /// from a host not reached.
    pub async fn serve(&self, from: Principal, stream: net::BiStream) {
        if let Some(store) = self.shared.store().await {
            store.serve(&from, stream).await;
        }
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

/// Returns `log`'s own principal on the kernel of `host`: the component `log` there, or the
/// operator.
fn own(host: Option<&Name>) -> Principal {
    host.map_or(Principal::Operator, |host| {
        Principal::Component(Placement {
            component: Name::from_static(LOG),
            host: host.clone(),
        })
    })
}

/// Defines `locket:keyvalue`'s `store`, `atomics` and `batch` in `linker`, over the [`View`]
/// `get` returns of an importer's store.
///
/// # Errors
///
/// Returns wasmtime's error where `linker` defines an interface already.
pub fn add_to_linker<T: Send + 'static>(
    linker: &mut Linker<T>,
    get: fn(&mut T) -> View<'_>,
) -> wasmtime::Result<()> {
    use bindings::locket::keyvalue::{atomics, batch, store};
    store::add_to_linker::<T, Served>(linker, get)?;
    atomics::add_to_linker::<T, Served>(linker, get)?;
    batch::add_to_linker::<T, Served>(linker, get)
}

/// Tells the watcher `instance`, in the store of `accessor`, `event`: its export
/// `locket:keyvalue/watcher`'s `on-set` with the event's value, or `on-delete` where it has none,
/// with a bucket of the event's topic pushed to the store's `table`.
///
/// # Errors
///
/// Returns the trap, or the error of an instance that exports no watcher.
pub async fn tell<T: Send + 'static>(
    accessor: &Accessor<T>,
    instance: Instance,
    table: fn(&mut T) -> &mut ResourceTable,
    event: Record,
) -> wasmtime::Result<()> {
    let watcher = accessor.with(|mut store| {
        let pre = instance.instance_pre(&store);
        watcher::GuestIndices::new(&pre)?.load(&mut store, &instance)
    })?;
    let bucket = Bucket { topic: event.topic };
    let bucket = accessor.with(|mut store| table(store.get()).push(bucket))?;
    match event.value {
        Some(value) => {
            watcher
                .call_on_set(accessor, bucket, event.key, value)
                .await
        }
        None => watcher.call_on_delete(accessor, bucket, event.key).await,
    }
}

/// Brings the component to each declaration `declaration` holds, one at a time, while it is
/// held.
async fn converging(
    shared: Weak<Shared>,
    mut declaration: watch::Receiver<Option<Arc<Declaration>>>,
) {
    let mut failures = 0;
    loop {
        let Some(held) = shared.upgrade() else {
            return;
        };
        let applied = declaration.borrow_and_update().clone();
        let whole = match &applied {
            Some(applied) => held.converge(applied).await,
            None => true,
        };
        drop(held);
        if whole {
            failures = 0;
            if declaration.changed().await.is_err() {
                return;
            }
            continue;
        }
        failures += 1;
        let wait = crate::backoff(OPENED, Duration::from_secs(10), failures);
        tokio::select! {
            biased;
            changed = declaration.changed() => if changed.is_err() {
                return;
            },
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// The first wait before a store that did not open is opened again; it doubles with each
/// failure.
const OPENED: Duration = Duration::from_millis(100);

impl Shared {
    /// Brings the component to `declaration`: the store where this host is a store host, and the
    /// store hosts the client asks. Returns whether it holds all of it: false where
    /// this host's store did not open, which [`converging`] opens again.
    async fn converge(&self, declaration: &Declaration) -> bool {
        let stores: Vec<String> = declaration.logs().into_iter().map(str::to_owned).collect();
        let host = self
            .host
            .as_ref()
            .filter(|host| stores.contains(&host.to_string()));
        let server = match host {
            Some(host) => self.open(host).await,
            None => {
                lock(&self.server).take();
                None
            }
        };
        self.local.send_replace(
            server
                .as_ref()
                .map_or_else(Weak::new, |server| server.downgrade()),
        );
        let Some(server) = server else {
            return host.is_none();
        };
        let configuration = Configuration {
            members: stores,
            topics: declaration.topics.clone(),
            initialise: self.first.load(Ordering::Relaxed),
        };
        if let Err(error) = server.configure(configuration).await
            && !error.is_transient()
        {
            tracing::warn!(host = ?self.host, error = %error, "failed to configure log");
        }
        true
    }

    /// Returns this host's store, waiting up to [`DEADLINE`] for it to open where the newest
    /// declaration names this host a store host.
    async fn store(&self) -> Option<Arc<Inner>> {
        let declaration = self.declaration.borrow().clone();
        let named = declaration.is_some_and(|declaration| {
            let host = self.host.as_ref().map(Name::as_str);
            host.is_some_and(|host| declaration.logs().contains(&host))
        });
        let mut local = self.local.subscribe();
        if named {
            let opened = local.wait_for(|store| store.strong_count() > 0);
            drop(tokio::time::timeout(DEADLINE, opened).await);
        }
        local.borrow().upgrade()
    }

    /// Returns the store of `host`, this one, opened where it is not.
    async fn open(&self, host: &Name) -> Option<Arc<Server>> {
        let held = lock(&self.server).clone();
        if held.is_some() {
            return held;
        }
        let opened = Server::open(
            &self.dir,
            host.as_str(),
            self.endpoint.clone(),
            self.declaration.subscribe(),
            self.clock.clone(),
            self.seed,
        );
        match opened.await {
            Ok(server) => {
                let server = Arc::new(server);
                *lock(&self.server) = Some(server.clone());
                Some(server)
            }
            Err(error) => {
                tracing::warn!(%host, error = %error, "failed to open log store");
                None
            }
        }
    }
}

/// What an importer's host functions reach: its grant, and the log as it reaches it.
#[derive(Clone)]
pub struct Context {
    grants: Arc<BTreeMap<TopicName, BTreeSet<Use>>>,
    log: Log,
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("author", self.log.author())
            .finish_non_exhaustive()
    }
}

impl Context {
    /// Returns whether the grant lets the importer use `topic` so.
    fn uses(&self, topic: &TopicName, how: Use) -> bool {
        let uses = self.grants.get(topic);
        uses.is_some_and(|uses| uses.contains(&how))
    }

    /// Appends `puts` as the importer's.
    async fn append(&self, puts: Vec<Put>) -> crate::Result<std::ops::Range<Offset>> {
        self.log.append(puts).await
    }

    /// Returns the newest event of `key` on `topic`, as the importer reads it.
    async fn newest(&self, topic: &TopicName, key: &str) -> crate::Result<Option<Record>> {
        self.log.get(topic, key).await
    }
}

/// `locket:keyvalue` as bindgen links it: over an importer's [`View`].
struct Served;

impl HasData for Served {
    type Data<'a> = View<'a>;
}

/// What a host function of `log` reaches in an importer's store: its resources, and its
/// [`Context`].
#[derive(Debug)]
pub struct View<'a> {
    table: &'a mut ResourceTable,
    access: &'a Context,
}

impl<'a> View<'a> {
    /// Returns the view of an importer's store whose resources are `table`, and whose context
    /// is `context`.
    pub fn new(table: &'a mut ResourceTable, context: &'a Context) -> View<'a> {
        View {
            table,
            access: context,
        }
    }
}

/// `locket:keyvalue/store`'s `bucket`: the topic it is.
#[allow(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {
    /// The topic.
    pub(crate) topic: TopicName,
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
