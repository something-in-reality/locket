//! `reverse-proxy`: TLS, certificates, routing by name, and the forwarding of a module's name.
//!
//! On an edge, a host the declaration lists among its `edges`, it listens on the ports of its
//! settings [`HTTPS`] and [`HTTP`], and on each public port a host's `network` states, on every
//! address of both families, and serves each connection where the declaration's names send it
//! ([`routes`]): an app's name is terminated and each request handed to the imported
//! `wasi:http/handler`, which the kernel links to the component the name belongs to; a module's
//! name is carried, behind a PROXY protocol header, to the port of its host it reaches, through
//! the `reverse-proxy` of that host where it is another; the relay's name is passed to the
//! relay. The HTTP port redirects to HTTPS. On every host, its exported `wasi:http/handler`
//! answers the edge's `CONNECT` of a name of its own host ([`connect`]).
//!
//! Told each change of `locket:declaration@1` and `locket:certificate@1`, and at least every
//! fifteen minutes, an edge reads both again. A certificate is its host's alone: the edge serves
//! the certificates the topic holds for its own host, and orders by ACME, from the directory of
//! its setting [`ACME`], each name it terminates and the relay's that it has no certificate of,
//! or one with a third of its validity left, publishing the order's TLS-ALPN-01 challenge and
//! then the certificate. It answers the challenge of every edge's order of a name it serves, its
//! own first, since the CA may connect to any host the name points at. Every private key derives
//! from its seed, the setting [`KEY`](locket::schema::setting::KEY), and a name ([`key`]).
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

use std::cell::RefCell;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use bindings::exports::locket::keyvalue::watcher;
use bindings::exports::wasi::cli::run;
use bindings::exports::wasi::http::handler;
use futures::StreamExt as _;
use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};

use locket::keyvalue::store::Bucket;
use locket::schema::certificate::{self, Certificate};
use locket::schema::declaration::Declaration;
use locket::schema::identity::{Component, Id, Locket, Seed};
use locket::schema::{Name, Report};
use locket::tcp::SocketError;
use locket::{Topic, declaration, optional_setting, setting};
use wasip3::clocks::{monotonic_clock, system_clock};
use wasip3::http::types::{ErrorCode, Request, Response};

use acme::{Acme, Pending};
use edge::{Edge, Ports};
use plan::{LEASE, State};
use relay::{Admitted, Relay};
use routes::Routes;
use tls::Certificates;

/// The setting that holds the URL of the ACME directory certificates are ordered from.
pub const ACME: &str = "acme";

/// The setting that holds the port HTTPS is served on: `443`.
pub const HTTPS: &str = "https";

/// The setting that holds the port that redirects to HTTPS: `80`.
pub const HTTP: &str = "http";

/// The setting that holds the loopback address the relay serves HTTPS on, to which a connection
/// for the relay's name is passed: `127.0.0.1:7843`.
pub const RELAY_HTTPS: &str = "relay-https";

/// The setting that holds the loopback port the relay's admission is answered on: `7844`.
pub const RELAY_ACCESS: &str = "relay-access";

/// The file of the relay's certificate chain, in the component's state directory.
pub const RELAY_CHAIN: &str = "relay-chain.pem";

/// The file of the relay's certificate's private key, in the component's state directory.
pub const RELAY_KEY: &str = "relay-key.pem";

/// Why `reverse-proxy` stopped, a connection ended, or an order failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A setting holds what its grammar refuses.
    #[error("invalid setting `{setting}`")]
    Setting {
        /// The setting.
        setting: &'static str,
        /// Why it is refused.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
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
        source: SocketError,
    },
    /// A listener ended.
    #[error("listener on port {0} ended")]
    Ended(u16),
    /// A connection failed.
    #[error("connection failed")]
    Io(#[from] std::io::Error),
    /// A connection's first bytes are no ClientHello.
    #[error("invalid ClientHello")]
    Hello(#[source] rustls::Error),
    /// A connection's ClientHello is larger than rustls reads.
    #[error("ClientHello too large")]
    TooLarge,
    /// The address a connection is carried to cannot be connected to.
    #[error("{address} unreachable")]
    Unreachable {
        /// The address.
        address: SocketAddr,
        /// Why.
        #[source]
        source: SocketError,
    },
    /// HTTP failed on a connection.
    #[error("HTTP failed")]
    Http(#[from] hyper::Error),
    /// The server's TLS cannot be configured.
    #[error("TLS unavailable")]
    Tls(#[from] rustls::Error),
    /// A certificate chain is not PEM.
    #[error("invalid PEM")]
    Chain(#[source] rustls::pki_types::pem::Error),
    /// A key does not sign for a certificate.
    #[error("certificate refused")]
    Unsigned(#[source] rustls::Error),
    /// A challenge certificate is not made.
    #[error("challenge certificate not made")]
    Challenge(#[source] rcgen::Error),
    /// A step of an order failed at the ACME directory.
    #[error("{step}")]
    Acme {
        /// The step.
        step: &'static str,
        /// Why.
        #[source]
        source: instant_acme::Error,
    },
    /// The directory offers no TLS-ALPN-01 challenge.
    #[error("no TLS-ALPN-01 challenge offered")]
    Unoffered,
    /// The directory found an order invalid.
    #[error("order invalid")]
    Invalid,
    /// An order took longer than its lease.
    #[error("order timed out")]
    Timeout,
    /// A certificate request is not made.
    #[error("certificate request not made")]
    Request(#[source] rcgen::Error),
    /// A certificate's key does not encode.
    #[error("certificate key not encoded")]
    Key(#[source] rcgen::Error),
    /// A PROXY protocol header is not made.
    #[error("PROXY header not made")]
    Header(#[source] proxy_header::Error),
    /// A connection carried to another host failed.
    #[error("carrying failed: {0:?}")]
    Carry(ErrorCode),
    /// The host that serves a name refused a connection carried to it.
    #[error("carrying refused with status {0}")]
    Refused(u16),
    /// The host is no longer an edge.
    #[error("no longer an edge")]
    Unedged,
}

/// The component's settings.
#[derive(Debug)]
struct Settings {
    /// The host it runs on.
    host: Name,
    /// The locket's id.
    locket: Id<Locket>,
    key: Seed<Component>,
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
            key: setting(locket::schema::setting::KEY)?,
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

/// What wakes the controller, once `run` has made it. A static, not a thread local: each
/// component-model task, the watcher's calls and `run`, holds thread locals of its own.
static WAKE: OnceLock<UnboundedSender<()>> = OnceLock::new();

/// Wakes the controller, where `run` has made it; before, `run`'s first round reads the topics.
fn wake() {
    if let Some(wake) = WAKE.get() {
        let _ = wake.unbounded_send(());
    }
}

/// The component: it exports `wasi:cli/run`, `locket:keyvalue/watcher` and
/// `wasi:http/handler`.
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

impl watcher::Guest for ReverseProxy {
    async fn on_set(_: Bucket, _: String, _: Vec<u8>) {
        wake();
    }

    async fn on_delete(_: Bucket, _: String) {
        wake();
    }
}

impl handler::Guest for ReverseProxy {
    /// Answers the edge's `CONNECT` of a name of this host ([`connect::answer`]).
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let host: Name = setting(locket::schema::setting::HOST)
            .map_err(|error| ErrorCode::InternalError(Some(error.to_string())))?;
        let declaration = declaration()
            .await
            .map_err(|error| ErrorCode::InternalError(Some(error.to_string())))?;
        connect::answer(request, &host, declaration.as_ref()).await
    }
}

/// Waits until the declaration lists this host among the edges, then serves the edge's ports
/// and holds its certificates until a listener ends or the host is no longer an edge.
async fn serve() -> Result<Infallible, Error> {
    let settings = Settings::read()?;
    let (sender, mut woken) = mpsc::unbounded();
    WAKE.set(sender).expect("an instance runs once");
    while !edges(declaration().await?.as_ref(), &settings.host) {
        woken.next().await;
    }
    let certificates = Arc::new(Certificates::default());
    let (ended, mut listeners) = mpsc::unbounded();
    let edge = Rc::new(Edge::new(
        tls::config(Arc::clone(&certificates))?,
        settings.ports,
        ended,
    ));
    edge.route(Routes::new(None, &settings.host, settings.ports, None))?;
    let admitted = Rc::new(Admitted::new(settings.locket));
    let controller = Rc::new(Controller {
        host: settings.host.clone(),
        key: settings.key,
        acme: settings.acme,
        ports: settings.ports,
        relay: settings.relay.clone(),
        admitted: Rc::clone(&admitted),
        written: RefCell::new(None),
        edge,
        certificates,
        account: RefCell::new(None),
        state: RefCell::new(State::new(&settings.host)),
    });
    let ended = async move {
        match listeners.next().await {
            Some(ended) => ended,
            None => std::future::pending().await,
        }
    };
    let mut stopping: Vec<Pin<Box<dyn Future<Output = Error>>>> =
        vec![Box::pin(ended), Box::pin(controller.reconcile(woken))];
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
/// on the topic on the declaration's names, and the relay's certificate and admission.
#[derive(Debug)]
struct Controller {
    /// The host the edge runs on, whose certificates it serves and orders.
    host: Name,
    key: Seed<Component>,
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
}

impl Controller {
    /// Reconciles each time it is woken, a name falls due, or [`LEASE`] passes; after a failure,
    /// again after [`plan::backoff`]. Returns once the host is no longer an edge.
    async fn reconcile(self: Rc<Self>, mut woken: UnboundedReceiver<()>) -> Error {
        let mut failures: u32 = 0;
        loop {
            let wake = match self.round().await {
                Ok(wake) => {
                    failures = 0;
                    wake
                }
                Err(Error::Unedged) => return Error::Unedged,
                Err(error) => {
                    eprintln!("edge not reconciled: {}", Report::new(&error));
                    failures = failures.saturating_add(1);
                    Some(now() + plan::backoff(failures))
                }
            };
            let now = now();
            let wake = wake.unwrap_or(u64::MAX).min(now + LEASE);
            let timer = monotonic_clock::wait_for(wake.saturating_sub(now) * 1_000_000_000);
            futures::future::select(woken.next(), pin!(timer)).await;
            while woken.try_recv().is_ok() {}
        }
    }

    /// Reads the declaration and the certificates; routes the edge's ports, serves this edge's
    /// certificates, writes the relay's, answers the challenge of each name it serves that the
    /// plan names, removes its certificates no name needs, and begins each order due. Returns when
    /// the next name falls due.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unedged`] where the declaration no longer lists the host among the
    /// edges, and the error of a step that failed.
    async fn round(self: &Rc<Self>) -> Result<Option<u64>, Error> {
        let declaration = declaration().await?;
        if declaration.is_some() && !edges(declaration.as_ref(), &self.host) {
            return Err(Error::Unedged);
        }
        let relay = self
            .relay
            .as_ref()
            .map(|relay| (relay.name.as_str(), relay.address));
        let routes = Routes::new(declaration.as_ref(), &self.host, self.ports, relay);
        let names = declaration.as_ref().map(|_| routes.certified());
        if let Some(declaration) = &declaration {
            self.admitted.declare(declaration);
        }
        self.edge.route(routes)?;
        let topic = Topic::<Certificate>::open().await?;
        let (own, others): (Vec<_>, Vec<_>) = topic
            .values()
            .await?
            .into_iter()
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
        for (name, error) in self.certificates.hold(&own, &answering, &self.key) {
            eprintln!("certificate of {name} not served: {}", Report::new(&error));
        }
        self.write(&own).await?;
        for (name, chain) in plan.order {
            wit_bindgen::spawn_local(Rc::clone(self).obtain(name, chain));
        }
        for name in plan.remove {
            topic.delete(&self.held(name)).await?;
        }
        Ok(plan.wake)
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
        let key = key::certificate(&self.key, &relay.name.to_ascii_lowercase());
        relay::write(&chain, &key).await?;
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
        wake();
    }

    /// Orders the certificate of `name`: begins the order, publishes its challenge beside
    /// `chain`, and proceeds where the plan says so; then publishes the certificate issued, or
    /// withdraws the challenge, keeping `chain`.
    async fn order(self: &Rc<Self>, name: &str, chain: Option<String>) -> Result<(), Error> {
        let topic = Topic::<Certificate>::open().await?;
        let pending = self.account().await?.order(name).await?;
        let event = |chain, challenge| Certificate {
            host: self.host.clone(),
            name: name.to_owned(),
            chain,
            challenge,
        };
        topic
            .set(&event(chain.clone(), Some(pending.digest())))
            .await?;
        let issued = self.proceed(name, pending).await;
        let ended = match &issued {
            Ok(Some(issued)) => event(Some(issued.clone()), None),
            Ok(None) | Err(_) => event(chain, None),
        };
        topic.set(&ended).await?;
        issued.map(drop)
    }

    /// Reads the topics again, its challenge published, and finishes `pending` where the plan
    /// says this edge's order of `name` proceeds: returns the chain issued, or `None` where it
    /// withdraws.
    async fn proceed(
        self: &Rc<Self>,
        name: &str,
        pending: Pending,
    ) -> Result<Option<String>, Error> {
        let round: Pin<Box<dyn Future<Output = Result<Option<u64>, Error>> + '_>> =
            Box::pin(self.round());
        round.await?;
        if !self.state.borrow().proceeds(name, now()) {
            return Ok(None);
        }
        let key = key::certificate(&self.key, name);
        Ok(Some(pending.finish(name, &key).await?))
    }

    /// Returns the account at the ACME directory, made the first time.
    async fn account(&self) -> Result<Rc<Acme>, Error> {
        if let Some(account) = self.account.borrow().clone() {
            return Ok(account);
        }
        let key = key::account(&self.key, &self.acme);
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
            "locket:keyvalue/store@0.1.0": ::locket::keyvalue::store,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:sockets/types@0.3.2": ::wasip3::sockets::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:http/handler@0.3.2": generate,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
        },
    });

    export!(ReverseProxy with_types_in self);
}
