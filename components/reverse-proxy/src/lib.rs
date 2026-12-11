//! `reverse-proxy`: TLS, certificates, routing by hostname, and the forwarding of a module's
//! hostname.
//!
//! On an edge, a host the declaration lists among its `edges`, it listens on the ports of its
//! settings [`HTTPS`] and [`HTTP`], and on each public port a host's `hostnames` state, on every
//! address of both families, and serves each connection where the declaration's hostnames send
//! it ([`routes`]): an app's hostname is terminated and each request handed to the imported
//! `wasi:http/handler`, which the kernel links to the component the hostname belongs to; a
//! module's hostname is carried, behind a PROXY protocol header, to the port of its host it
//! reaches, through the `reverse-proxy` of that host where it is another; the relay's hostname is
//! passed to the relay. The HTTP port redirects to HTTPS. On every host, its exported
//! `wasi:http/handler` answers the edge's `CONNECT` of a hostname of its own host ([`connect`]).
//!
//! `run` subscribes to `locket:declaration@3`, and holds the newest declaration the locket's key
//! signed for the exported handler. Once the declaration lists the host among the edges, it
//! subscribes to `locket:certificate@1` too, and reconciles at each change of either topic, at
//! the end of each of its orders, and at least every fifteen minutes, each time over a table
//! that holds every event it appended itself. A certificate is its host's alone: the edge serves
//! the certificates the topic holds for its own host, and orders by ACME, from the directory of
//! its setting [`ACME`], each name it terminates and the relay's that it has no certificate of,
//! or one with a third of its validity left, publishing the order's TLS-ALPN-01 challenge and
//! then the certificate. It answers the challenge of every edge's order of a name it serves, its
//! own first, since the CA may connect to any host the name points at. Each certificate's key is
//! the component's key named by the certificate's name, which signs through `locket:identity`;
//! the ACME account's and the relay certificate's are held in memory, as settings ([`key`]).
//!
//! Where the locket states a relay, the setting [`RELAY`](locket::schema::setting::RELAY), the
//! edge writes the relay's certificate into its own state directory and answers the relay's
//! admission on the loopback port of its setting [`RELAY_ACCESS`] ([`relay`]).

mod acme;
mod connect;
mod edge;
mod forward;
mod key;
mod plan;
mod proxy;
mod relay;
mod routes;
mod tls;

use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use backon::BackoffBuilder as _;
use bindings::exports::wasi::cli::run;
use bindings::exports::wasi::http::handler;
use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use futures::{FutureExt as _, StreamExt as _};
use parking_lot::Mutex;

use locket::schema::certificate::{self, Certificate};
use locket::schema::declaration::Declaration;
use locket::schema::identity::{Id, Locket};
use locket::schema::log::{Offset, Start, Table};
use locket::schema::{Name, Report};
use locket::{Declarations, Subscription, Topic, optional_setting, setting};
use tokio::sync::watch;
use wasip3::clocks::system_clock;
use wasip3::http::types::{ErrorCode, Request, Response};

use acme::{Acme, Pending};
use edge::{Edge, Ports};
use key::Named;
use plan::{LEASE, State};
use relay::{Admitted, Relay};
use routes::Routes;
use rustls::pki_types::PrivatePkcs8KeyDer;
use tls::Certificates;

/// The setting that holds the URL of the ACME directory certificates are ordered from.
const ACME: &str = "acme";

/// The setting that holds the port HTTPS is served on: `443`.
const HTTPS: &str = "https";

/// The setting that holds the port that redirects to HTTPS: `80`.
const HTTP: &str = "http";

/// The setting that holds the loopback address the relay serves HTTPS on, to which a connection
/// for the relay's name is passed: `127.0.0.1:7843`.
const RELAY_HTTPS: &str = "relay-https";

/// The setting that holds the loopback port the relay's admission is answered on: `7844`.
const RELAY_ACCESS: &str = "relay-access";

/// The file of the relay's certificate chain, in the component's state directory.
const RELAY_CHAIN: &str = "relay-chain.pem";

/// The file of the relay's certificate's private key, in the component's state directory.
const RELAY_KEY: &str = "relay-key.pem";

/// Why `reverse-proxy` stopped, a connection ended, or an order failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The host is no longer an edge.
    #[error("no longer an edge")]
    Unedged,
    /// A request of locket failed: a setting, the log, or the declaration.
    #[error(transparent)]
    Locket(#[from] locket::schema::Error),
    /// A port cannot be listened on.
    #[error("port {port} unavailable")]
    Listen {
        /// The port.
        port: u16,
        /// Why.
        #[source]
        source: wasip3::sockets::types::ErrorCode,
    },
    /// A connection failed: I/O, a ClientHello, HTTP, a PROXY header, a carried connection, or a
    /// listener that ended.
    #[error("connection failed")]
    Connection(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The server's TLS cannot be configured, or a certificate chain is not PEM.
    #[error("TLS unavailable")]
    Tls(#[from] rustls::Error),
    /// A key does not sign for a certificate.
    #[error("certificate refused")]
    Unsigned(#[source] rustls::Error),
    /// A step of an order failed: the directory, the challenge, the request, its timeout.
    #[error("{step} failed")]
    Order {
        /// The step.
        step: &'static str,
        /// Why.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Connection(Box::new(error))
    }
}

impl From<hyper::Error> for Error {
    fn from(error: hyper::Error) -> Self {
        Self::Connection(Box::new(error))
    }
}

/// Returns the closure that makes an [`Error::Order`] of `step` from its cause.
pub(crate) fn order<E>(step: &'static str) -> impl Fn(E) -> Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    move |source| Error::Order {
        step,
        source: Box::new(source),
    }
}

/// The component's settings.
#[derive(Debug)]
struct Settings {
    /// The host it runs on.
    host: Name,
    /// The locket's id.
    locket: Id<Locket>,
    acme: String,
    ports: Ports,
    /// The locket's relay, where it states one.
    relay: Option<Relay>,
}

impl Settings {
    /// Reads the settings.
    fn read() -> Result<Settings, Error> {
        let relay = match optional_setting::<String>(locket::schema::setting::RELAY)? {
            Some(name) => Some(Relay {
                name,
                address: setting(RELAY_HTTPS)?,
                access: setting(RELAY_ACCESS)?,
            }),
            None => None,
        };
        Ok(Settings {
            host: setting(locket::schema::setting::HOST)?,
            locket: setting(locket::schema::setting::LOCKET_ID)?,
            acme: setting(ACME)?,
            ports: Ports {
                https: setting(HTTPS)?,
                http: setting(HTTP)?,
            },
            relay,
        })
    }
}

/// Returns the time, in seconds since the Unix epoch.
fn now() -> u64 {
    u64::try_from(system_clock::now().seconds).unwrap_or(0)
}

/// The declaration `run` holds: the newest of `locket:declaration@3` the locket's key signed. A
/// static, not a thread local: each component-model task, `run` and each request, holds thread
/// locals of its own.
static DECLARATION: Mutex<Option<Arc<Declaration>>> = Mutex::new(None);

/// Returns the declaration `run` holds.
fn declared() -> Option<Arc<Declaration>> {
    let held = DECLARATION.lock();
    held.clone()
}

/// Holds `declaration` as [`DECLARATION`], and returns it.
fn hold(declaration: Declaration) -> Arc<Declaration> {
    let declaration = Arc::new(declaration);
    let mut held = DECLARATION.lock();
    *held = Some(Arc::clone(&declaration));
    declaration
}

/// The component: it exports `wasi:cli/run` and `wasi:http/handler`.
struct ReverseProxy;

impl run::Guest for ReverseProxy {
    async fn run() -> Result<(), ()> {
        let error = match serve().await {
            Ok(never) => match never {},
            Err(error) => error,
        };
        eprintln!("reverse-proxy stopped: {}", Report::new(&error));
        Err(())
    }
}

impl handler::Guest for ReverseProxy {
    /// Answers the edge's `CONNECT` of a name of this host ([`connect::answer`]), as the
    /// declaration `run` holds states it.
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let host: Name = setting(locket::schema::setting::HOST)
            .map_err(|error| ErrorCode::InternalError(Some(error.to_string())))?;
        connect::answer(request, &host, declared().as_deref()).await
    }
}

/// Subscribes to the declaration and waits until it lists this host among the edges, then
/// subscribes to the certificates, serves the edge's ports and holds its certificates until a
/// listener ends, a subscription ends, or the host is no longer an edge.
async fn serve() -> Result<Infallible, Error> {
    let settings = Settings::read()?;
    let mut declarations = locket::declarations().await?;
    loop {
        let declaration = hold(declarations.next().await?);
        if edges(Some(&*declaration), &settings.host) {
            break;
        }
    }
    let mut certified = Topic::<Certificate>::new().subscribe(Start::Newest).await?;
    let mut held = Table::default();
    certified.changed(&mut held).await?;
    let certificates = Arc::new(Certificates::default());
    let (ended, mut listeners) = mpsc::unbounded();
    let edge = Rc::new(Edge::new(
        tls::config(Arc::clone(&certificates))?,
        settings.ports,
        ended,
    ));
    edge.route(Routes::new(None, &settings.host, settings.ports, None))?;
    let admitted = Rc::new(Admitted::new(settings.locket));
    let (ordered, orders) = mpsc::unbounded();
    let controller = Rc::new(Controller {
        host: settings.host.clone(),
        acme: settings.acme,
        ports: settings.ports,
        relay: settings.relay.clone(),
        admitted: Rc::clone(&admitted),
        written: RefCell::new(None),
        edge,
        certificates,
        account: RefCell::new(None),
        state: RefCell::new(State::new(&settings.host)),
        appended: Cell::new(None),
        planned: watch::Sender::new(Offset::default()),
        ordered,
    });
    let ended = async move {
        match listeners.next().await {
            Some(ended) => ended,
            None => std::future::pending().await,
        }
    };
    let reconciled = async move {
        let ended = controller.reconcile(declarations, certified, held, orders);
        match ended.await {
            Ok(never) => match never {},
            Err(error) => error,
        }
    };
    let mut stopping: Vec<Pin<Box<dyn Future<Output = Error>>>> =
        vec![Box::pin(ended), Box::pin(reconciled)];
    if let Some(relay) = settings.relay {
        stopping.push(Box::pin(relay::admit(admitted, relay.access)));
    }
    Err(futures::future::select_all(stopping).await.0)
}

/// Returns whether `declaration` lists `host` among the edges.
fn edges(declaration: Option<&Declaration>, host: &Name) -> bool {
    declaration.is_some_and(|declaration| declaration.edges.contains(host))
}

/// The certificates' controller: it converges this edge's routes, its TLS and its certificates
/// on the topic on the declaration's hostnames, and the relay's certificate and admission.
#[derive(Debug)]
struct Controller {
    /// The host the edge runs on, whose certificates it serves and orders.
    host: Name,
    /// The URL of the ACME directory.
    acme: String,
    ports: Ports,
    relay: Option<Relay>,
    admitted: Rc<Admitted>,
    /// The relay's chain last written.
    written: RefCell<Option<String>>,
    edge: Rc<Edge>,
    certificates: Arc<Certificates>,
    /// The account at the directory, once made.
    account: RefCell<Option<Rc<Acme>>>,
    state: RefCell<State>,
    /// The offset of the newest event this edge appended to the certificate topic.
    appended: Cell<Option<Offset>>,
    /// The end of the certificate table the plan last held.
    planned: watch::Sender<Offset>,
    /// What an order sends as it ends, which wakes the controller.
    ordered: UnboundedSender<()>,
}

impl Controller {
    /// Reconciles at each declaration of `declarations`, at each change of `certified`, which
    /// `certificates` folds, at the end of each order `orders` tells of, when a name falls due,
    /// and once [`LEASE`] passes; after a failure, again after the next of [`plan::WAITS`]. Each round is
    /// over `certificates` folded past the newest event this edge appended.
    ///
    /// # Errors
    ///
    /// Returns the error that ended a subscription, and [`Error::Unedged`] once the host is no
    /// longer an edge.
    async fn reconcile(
        self: Rc<Self>,
        mut declarations: Declarations,
        mut certified: Subscription<Certificate>,
        mut certificates: Table<Certificate>,
        mut orders: UnboundedReceiver<()>,
    ) -> Result<Infallible, Error> {
        let mut waits = plan::WAITS.build();
        loop {
            if let Some(appended) = self.appended.get() {
                certified.reach(&mut certificates, appended).await?;
            }
            let wake = match self.round(&certificates).await {
                Ok(wake) => {
                    waits = plan::WAITS.build();
                    wake
                }
                Err(Error::Unedged) => return Err(Error::Unedged),
                Err(error) => {
                    eprintln!("edge not reconciled: {}", Report::new(&error));
                    let wait = waits.next().expect("the waits are without end");
                    Some(now() + wait.as_secs())
                }
            };
            let now = now();
            let wake = wake.unwrap_or(u64::MAX).min(now + LEASE);
            let wait = Duration::from_secs(wake.saturating_sub(now));
            futures::select! {
                declaration = declarations.next().fuse() => {
                    hold(declaration?);
                },
                changed = certified.changed(&mut certificates).fuse() => changed?,
                _ = orders.next() => {},
                () = locket::sleep(wait).fuse() => {},
            }
            while orders.try_recv().is_ok() {}
        }
    }

    /// Routes the edge's ports by the declaration `run` holds; serves this edge's certificates
    /// among `certificates`, writes the relay's, answers the challenge of each name it serves
    /// that the plan names, removes its certificates no name needs, and begins each order due.
    /// Returns when the next name falls due.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unedged`] where the declaration no longer lists the host among the
    /// edges, and the error of a step that failed.
    async fn round(
        self: &Rc<Self>,
        certificates: &Table<Certificate>,
    ) -> Result<Option<u64>, Error> {
        let declaration = declared();
        let declaration = declaration.as_deref();
        if declaration.is_some() && !edges(declaration, &self.host) {
            return Err(Error::Unedged);
        }
        let relay = self
            .relay
            .as_ref()
            .map(|relay| (relay.name.as_str(), relay.address));
        let routes = Routes::new(declaration, &self.host, self.ports, relay);
        let names = declaration.map(|_| routes.certified());
        if let Some(declaration) = declaration {
            self.admitted.declare(declaration);
        }
        self.edge.route(routes)?;
        let (own, others): (Vec<_>, Vec<_>) = certificates
            .iter()
            .filter_map(|(_, held)| held.value.clone())
            .partition(|held| held.host == self.host);
        let served = |held: &Certificate| {
            names
                .as_ref()
                .is_some_and(|names| names.contains(&held.name))
        };
        let others: Vec<_> = others.into_iter().filter(served).collect();
        let now = now();
        let (plan, answering) = {
            let mut state = self.state.borrow_mut();
            state.declare(names);
            state.hold(own.clone(), others, now);
            let plan = state.plan(now);
            for (name, _) in &plan.order {
                state.begin(name);
            }
            (plan, state.answering(now))
        };
        self.planned.send_replace(certificates.end());
        // The relay serves its own certificate: a connection for its name is passed to it
        // untouched.
        let terminated: Vec<Certificate> = (own.iter())
            .filter(|held| !self.relays(&held.name))
            .cloned()
            .collect();
        for (name, error) in self.certificates.hold(&terminated, &answering) {
            eprintln!("certificate of {name} not served: {}", Report::new(&error));
        }
        self.write(&own).await?;
        for (name, chain) in plan.order {
            wit_bindgen::spawn_local(Rc::clone(self).obtain(name, chain));
        }
        let topic = Topic::<Certificate>::new();
        for name in plan.remove {
            self.append(topic.delete(&self.held(name))).await?;
        }
        Ok(plan.wake)
    }

    /// Awaits `append`, an append of this edge's to the certificate topic, and records its
    /// offset where it is the newest this edge appended: the next round is over a table that
    /// holds the event.
    async fn append(
        &self,
        append: impl Future<Output = locket::schema::Result<Offset>>,
    ) -> Result<Offset, Error> {
        let offset = append.await?;
        self.appended.set(self.appended.get().max(Some(offset)));
        Ok(offset)
    }

    /// Writes the relay's certificate among `own`, this edge's, where it is not the one last
    /// written.
    async fn write(&self, own: &[Certificate]) -> Result<(), Error> {
        let Some(relay) = &self.relay else {
            return Ok(());
        };
        let held = own
            .iter()
            .find(|held| held.name == relay.name.to_ascii_lowercase());
        let Some(chain) = held.and_then(|held| held.chain.clone()) else {
            return Ok(());
        };
        if self.written.borrow().as_ref() == Some(&chain) {
            return Ok(());
        }
        relay::write(&chain, &key::held(key::RELAY)?).await?;
        *self.written.borrow_mut() = Some(chain);
        Ok(())
    }

    /// Returns the key of this edge's certificate of `name`.
    fn held(&self, name: String) -> certificate::Key {
        certificate::Key {
            host: self.host.clone(),
            name,
        }
    }

    /// Orders the certificate of `name`, serving `chain` until it is issued, records how the
    /// order ended, and wakes the controller.
    async fn obtain(self: Rc<Self>, name: String, chain: Option<String>) {
        let ordered = self.order(&name, chain).await;
        if let Err(error) = &ordered {
            eprintln!("certificate of {name} not obtained: {}", Report::new(error));
        }
        self.state.borrow_mut().end(&name, ordered.is_ok(), now());
        let _ = self.ordered.unbounded_send(());
    }

    /// Orders the certificate of `name`: begins the order, publishes its challenge beside
    /// `chain`, and proceeds where the plan says so; then publishes the certificate issued, or
    /// withdraws the challenge, keeping `chain`.
    async fn order(&self, name: &str, chain: Option<String>) -> Result<(), Error> {
        let topic = Topic::<Certificate>::new();
        let pending = self.account().await?.order(name).await?;
        let event = |chain, challenge| Certificate {
            host: self.host.clone(),
            name: name.to_owned(),
            chain,
            challenge,
        };
        let challenged = event(chain.clone(), Some(pending.digest()));
        let published = self.append(topic.set(&challenged)).await?;
        let issued = self.proceed(name, pending, published).await;
        let ended = match &issued {
            Ok(Some(issued)) => event(Some(issued.clone()), None),
            Ok(None) | Err(_) => event(chain, None),
        };
        self.append(topic.set(&ended)).await?;
        issued.map(drop)
    }

    /// Waits until the plan holds the event of the order's challenge at `published`, and
    /// finishes `pending` where the plan says this edge's order of `name` proceeds: returns the
    /// chain issued, or `None` where it withdraws.
    async fn proceed(
        &self,
        name: &str,
        pending: Pending,
        published: Offset,
    ) -> Result<Option<String>, Error> {
        let mut planned = self.planned.subscribe();
        let reached = planned.wait_for(|end| *end > published).await;
        drop(reached.expect("the controller holds the plan's sender"));
        if !self.state.borrow().proceeds(name, now()) {
            return Ok(None);
        }
        let chain = if self.relays(name) {
            pending.finish(name, &key::held(key::RELAY)?).await?
        } else {
            pending.finish(name, &Named::new(name)?).await?
        };
        Ok(Some(chain))
    }

    /// Returns whether `name` is the relay's, whose certificate's key is held as a setting.
    fn relays(&self, name: &str) -> bool {
        (self.relay.as_ref()).is_some_and(|relay| relay.name.eq_ignore_ascii_case(name))
    }

    /// Returns the account at the ACME directory, made the first time.
    async fn account(&self) -> Result<Rc<Acme>, Error> {
        if let Some(account) = self.account.borrow().clone() {
            return Ok(account);
        }
        let key = PrivatePkcs8KeyDer::from(key::held(key::ACCOUNT)?.serialize_der());
        let account = Rc::new(Acme::new(&self.acme, key).await?);
        *self.account.borrow_mut() = Some(Rc::clone(&account));
        Ok(account)
    }
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`ReverseProxy`].
mod bindings {
    #![allow(unsafe_code)]

    use super::ReverseProxy;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:reverse-proxy-component/reverse-proxy",
        with: {
            "locket:log/log@1.0.0": ::locket::log::log,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:sockets/types@0.3.2": ::wasip3::sockets::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:http/handler@0.3.2": generate,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:identity/identity@1.0.0": generate,
        },
        // rustls and rcgen sign synchronously, within the async tasks of `wasi:cli/run` and
        // `wasi:http/handler`: the call blocks the task until the kernel answers. `locket`'s
        // binding of `locket:identity` is async, so the component binds `key` and `sign` itself.
        sync: [
            "import:locket:identity/identity@1.0.0#key",
            "import:locket:identity/identity@1.0.0#sign",
        ],
    });

    export!(ReverseProxy with_types_in self);
}
