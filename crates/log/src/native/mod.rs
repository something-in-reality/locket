//! [`Component`], the native `log` component of a kernel. It provides the client on every host,
//! the store on the `log` hosts, and `locket:log` for each importer ([`add_to_linker`]).
//!
//! The `log` hosts are the declaration's `logs`. Each of them opens its store and applies the
//! declaration's members and topics to it. The first of them initialises the log if no member's
//! store has one, whichever declaration it received. The kernel's log follows the declaration's
//! `log` hosts, and its own store if it has one. Every request between kernels, from a client or
//! from Raft, is one stream of the protocol [`ALPN`](crate::ALPN) on the kernel's endpoint, sent
//! to the host the declaration lists; the kernel that accepts it identifies who opened it
//! ([`Component::serve`]). A `log` host admits an append or a read by the author's grant in the
//! declaration. An importer reaches the log as its own principal ([`Component::log`]), and every
//! event appended through an import has the importer as its author. The host's status reports
//! `log` in the state of this host's store ([`Component::state`]).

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
    /// The task that applies each declaration the component receives, aborted when the last
    /// clone is dropped.
    _converging: Arc<AbortOnDropHandle<()>>,
}

/// The state of the component, shared with its tasks.
struct Shared {
    /// The host of its kernel; `None` for the operator's kernel.
    host: Option<Name>,
    dir: PathBuf,
    clock: Arc<dyn HostWallClock + Send + Sync>,
    /// The kernel's seed, from which a store's id and its Raft node's randomness are derived.
    seed: u64,
    /// The kernel's endpoint, on which the logs of other kernels are reached.
    endpoint: net::Endpoint,
    declaration: watch::Sender<Option<Arc<Declaration>>>,
    /// This host's server, while it is open.
    local: watch::Sender<Weak<Inner>>,
    /// The state of this host's store.
    state: watch::Sender<State>,
    /// The log as the `log` component reaches it, following the `log` hosts and `local`.
    log: Log,
    server: Mutex<Option<Arc<Server>>>,
}

impl Component {
    /// Returns the `log` component of the kernel of `host` (`None` for the operator's kernel).
    /// It reaches the logs of other kernels on `endpoint`, at the ids listed by the declaration
    /// it receives; opens the store under `dir` if the declaration lists this host as a `log`
    /// host; stamps events with the time of `clock`; and derives a store's id and its Raft
    /// node's randomness from `seed`.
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

    /// Returns the log as `author` of this kernel reaches it, following the `log` hosts of each
    /// declaration the component receives, and this host's own store if it has one.
    #[must_use]
    pub fn log(&self, author: Principal) -> Log {
        self.shared.log.by(author)
    }

    /// Returns a receiver of the state of this host's store, which the host's status reports for
    /// `log`: [`State::Running`] if the host has no store or its store is open,
    /// [`State::Loading`] while it opens for the first time, and [`State::Restarting`], with the
    /// reason it did not open, while it is reopened with backoff.
    #[must_use]
    pub fn state(&self) -> watch::Receiver<State> {
        self.shared.state.subscribe()
    }

    /// Closes this host's store when the host stops: Raft shuts down and the store is closed.
    /// The component then serves no further request from its own store.
    pub async fn close(&self) {
        let server = self.shared.server.lock().take();
        self.shared.local.send_replace(Weak::new());
        if let Some(server) = server {
            server.close().await;
        }
    }

    /// Applies `declaration`, its `log` hosts and its topics, to the component.
    pub fn apply(&self, declaration: &Arc<Declaration>) {
        self.shared
            .declaration
            .send_replace(Some(declaration.clone()));
    }

    /// Serves the single request carried by `stream`, a stream of [`ALPN`](crate::ALPN), with
    /// this host's store. `from` is the principal that opened it, the `log` of a host or the
    /// operator, as identified by the kernel that accepted it. If this host has no store, the
    /// stream ends without a response, as if the host had not been reached.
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

/// Returns the principal of `log` on the kernel of `host`: the component `log` on that host, or
/// the operator.
fn own(host: Option<&Name>) -> Principal {
    host.map_or(Principal::Operator, |host| {
        Principal::Component(Placement {
            component: Name::from_static(LOG),
            host: host.clone(),
        })
    })
}

/// Defines `locket:log/log` in `linker`, over the [`View`] that `get` returns for an importer's
/// store.
///
/// # Errors
///
/// Returns wasmtime's error if `linker` already defines the interface.
pub fn add_to_linker<T: Send + 'static>(
    linker: &mut Linker<T>,
    get: fn(&mut T) -> View<'_>,
) -> wasmtime::Result<()> {
    link::add_to_linker(linker, get)
}

/// The bindgen data type for `locket:log`, over an importer's [`View`].
struct Served;

impl HasData for Served {
    type Data<'a> = View<'a>;
}

/// The part of an importer's store that a host function of `log` uses: the log as the importer
/// reaches it.
#[derive(Debug)]
pub struct View<'a> {
    log: &'a Log,
}

impl<'a> View<'a> {
    /// Returns the view of the store of an importer that reaches the log as `log`, the log of
    /// its own principal ([`Component::log`]).
    pub fn new(log: &'a Log) -> View<'a> {
        View { log }
    }
}

/// Applies each declaration that `declaration` receives, one at a time, for as long as the
/// component exists.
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

/// The delays before a store that failed to open is reopened, after each consecutive failure.
/// They start at a tenth of a second and double up to ten seconds, with no limit on retries.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(100))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

impl Shared {
    /// Applies `declaration` to the component: the store if this host is a `log` host, and the
    /// `log` hosts the client sends to. Returns whether all of it was applied, which is false if
    /// this host's store did not open; [`converging`] then reopens it.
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

    /// Returns this host's store. If the newest declaration lists this host as a `log` host,
    /// waits up to [`DEADLINE`] for the store to open.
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

    /// Reports the store as in `state`, if it is not already.
    fn show(&self, state: State) {
        self.state.send_if_modified(|held| {
            let changed = *held != state;
            *held = state;
            changed
        });
    }

    /// Returns the store of `host`, which is this host, opening it if it is not open.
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
