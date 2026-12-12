//! [`Component`], `log` as a native component of a kernel: the client everywhere, the store on the
//! `log` hosts, and `locket:log` for each importer ([`add_to_linker`]).
//!
//! The `log` hosts are the declaration's `logs`; a host among them opens its store and applies
//! the declaration's members and topics to it. The first of them begins the log where no member's
//! store holds one, whichever declaration told it. The kernel's log follows the declaration: its
//! `log` hosts, and its own store where it has one. Every request between kernels, a client's and
//! Raft's alike, is one stream of the protocol [`ALPN`](crate::ALPN) on the kernel's endpoint, to
//! the host the declaration lists; the kernel that accepts it names who opened it
//! ([`Component::serve`]). A `log` host admits an append or a read by the author's grant in the
//! declaration: an importer reaches the log as its own principal ([`Component::log`]), and
//! every event an import appends is its importer's. The state of this host's store is the state
//! the host's status shows `log` in ([`Component::state`]).

mod link;

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use parking_lot::Mutex;
use schema::declaration::Declaration;
use schema::kernel::{Ended, State};
use schema::native::LOG;
use schema::{Name, Placement, Principal, Transient as _};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;
use wasmtime::component::{HasData, Linker};
use wasmtime_wasi::HostWallClock;

use crate::Log;
use crate::event::Configuration;
use crate::server::Server;
use crate::server::{DEADLINE, Inner};
use crate::wire::Hosts;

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
    /// This host's server, while it is open.
    local: watch::Sender<Weak<Inner>>,
    /// The state of this host's store.
    state: watch::Sender<State>,
    /// The log as `log` reaches it, following the `log` hosts and `local`.
    log: Log,
    server: Mutex<Option<Arc<Server>>>,
}

impl Component {
    /// Returns `log` of the kernel of `host`, `None` for the operator's, which reaches the other
    /// kernels' on `endpoint`, at the ids the declaration it is told lists; opens the store under
    /// `dir` where the declaration names this host a `log` host; stamps events with `clock`'s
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
            local,
            state: watch::Sender::new(State::Running),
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
    /// component is told: its `log` hosts, and this host's own store where it is one.
    #[must_use]
    pub fn log(&self, author: Principal) -> Log {
        self.shared.log.by(author)
    }

    /// Returns the receiver of the state of this host's store, which the host's status shows
    /// `log` in: [`State::Running`] where the host keeps no store or its store is open,
    /// [`State::Loading`] while it first opens, and [`State::Restarting`] with why it did not open
    /// while it is opened again with backoff.
    #[must_use]
    pub fn state(&self) -> watch::Receiver<State> {
        self.shared.state.subscribe()
    }

    /// Closes this host's store, as the host stops: Raft shuts down and the store is closed;
    /// the component answers no further request of its own store.
    pub async fn close(&self) {
        let server = self.shared.server.lock().take();
        self.shared.local.send_replace(Weak::new());
        if let Some(server) = server {
            server.close().await;
        }
    }

    /// Brings the component to `declaration`: its `log` hosts and its topics.
    pub fn apply(&self, declaration: &Arc<Declaration>) {
        self.shared
            .declaration
            .send_replace(Some(declaration.clone()));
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

/// Defines `locket:log/log` in `linker`, over the [`View`] `get` returns of an importer's store.
///
/// # Errors
///
/// Returns wasmtime's error where `linker` defines the interface already.
pub fn add_to_linker<T: Send + 'static>(
    linker: &mut Linker<T>,
    get: fn(&mut T) -> View<'_>,
) -> wasmtime::Result<()> {
    link::add_to_linker(linker, get)
}

/// `locket:log` as bindgen links it: over an importer's [`View`].
struct Served;

impl HasData for Served {
    type Data<'a> = View<'a>;
}

/// What a host function of `log` reaches in an importer's store: the log as the importer
/// reaches it.
#[derive(Debug)]
pub struct View<'a> {
    log: &'a Log,
}

impl<'a> View<'a> {
    /// Returns the view of the store of an importer that reaches the log as `log`: the log of
    /// its own principal ([`Component::log`]).
    pub fn new(log: &'a Log) -> View<'a> {
        View { log }
    }
}

/// Brings the component to each declaration `declaration` holds, one at a time, while it is
/// held.
async fn converging(
    shared: Weak<Shared>,
    mut declaration: watch::Receiver<Option<Arc<Declaration>>>,
) {
    let mut waits = WAITS.build();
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
            waits = WAITS.build();
            if declaration.changed().await.is_err() {
                return;
            }
            continue;
        }
        let wait = waits.next().expect("the waits are without end");
        tokio::select! {
            biased;
            changed = declaration.changed() => if changed.is_err() {
                return;
            },
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// The waits before a store that did not open is opened again, after each failure in a row: from
/// a tenth of a second, doubled, up to ten seconds, without end.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(100))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

impl Shared {
    /// Brings the component to `declaration`: the store where this host is a `log` host, and the
    /// `log` hosts the client asks. Returns whether it holds all of it: false where
    /// this host's store did not open, which [`converging`] opens again.
    async fn converge(&self, declaration: &Declaration) -> bool {
        let members: Vec<String> = declaration.logs().into_iter().map(str::to_owned).collect();
        let host = self
            .host
            .as_ref()
            .filter(|host| members.contains(&host.to_string()));
        let server = match host {
            Some(host) => self.open(host).await,
            None => {
                self.server.lock().take();
                self.show(State::Running);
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
            members,
            topics: declaration.topics.clone(),
        };
        if let Err(error) = server.configure(configuration).await
            && !error.is_transient()
        {
            tracing::warn!(host = ?self.host, error = %error, "failed to configure log");
        }
        true
    }

    /// Returns this host's store, waiting up to [`DEADLINE`] for it to open where the newest
    /// declaration names this host a `log` host.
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

    /// Shows the store in `state`, where it is not in it already.
    fn show(&self, state: State) {
        self.state.send_if_modified(|held| {
            let changed = *held != state;
            *held = state;
            changed
        });
    }

    /// Returns the store of `host`, this one, opened where it is not.
    async fn open(&self, host: &Name) -> Option<Arc<Server>> {
        let held = self.server.lock().clone();
        if held.is_some() {
            return held;
        }
        self.state.send_if_modified(|state| {
            let first = *state == State::Running;
            if first {
                *state = State::Loading;
            }
            first
        });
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
                *self.server.lock() = Some(server.clone());
                self.show(State::Running);
                Some(server)
            }
            Err(error) => {
                tracing::warn!(%host, error = %error, "failed to open log store");
                self.show(State::Restarting(Ended::State(error.to_string())));
                None
            }
        }
    }
}
