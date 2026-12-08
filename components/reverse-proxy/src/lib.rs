//! `reverse-proxy`: TLS, certificates and routing by name.
//!
//! Run once loaded, it listens on the ports of its settings [`HTTPS`] and [`HTTP`], on every
//! address of both families. A connection to the HTTPS port is read as far as its ClientHello's
//! name: a name the setting [`PASS_THROUGH`] lists is passed through, bytes untouched, to its
//! loopback address; a name with a certificate is terminated and served as HTTP/1.1 or HTTP/2,
//! each request handed to the imported `wasi:http/handler`, which the kernel links to the
//! component the name belongs to; any other name is refused in the handshake. The HTTP port
//! redirects to HTTPS.
//!
//! Told each change of `locket:declaration@1` and `locket:certificate@1`, and at least every
//! fifteen minutes, it reads both again. A certificate is its host's alone: the edge serves the
//! certificates the topic holds for its own host, and orders by ACME, from the directory of its
//! setting [`DIRECTORY`], each name of the declaration it has no certificate of, or one with a
//! third of its validity left, publishing the order's TLS-ALPN-01 challenge and then the
//! certificate. It answers the challenge of every edge's order of a name it serves, its own
//! first, since the CA may connect to any host the name points at. Every private key derives
//! from its setting [`KEY`](locket::setting::KEY) and a name.

mod acme;
mod edge;
mod forward;
mod key;
mod passed;
mod plan;
mod tls;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

use bindings::exports::locket::keyvalue::watcher;
use bindings::exports::wasi::cli::run;
use bindings::wasi::config::store;
use futures::StreamExt as _;
use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use futures::future::Either;
use locket::certificate::{self, Certificate};
use locket::declaration::{Declaration, Signed};
use locket::guest::Topic;
use locket::guest::keyvalue::store::Bucket;
use locket::guest::tcp::SocketError;
use wasip3::clocks::{monotonic_clock, system_clock};

use acme::{Acme, Pending};
use edge::{Edge, Ports};
use key::Key;
use plan::{LEASE, State};
use tls::Certificates;

/// The setting that holds the URL of the ACME directory certificates are ordered from.
pub const DIRECTORY: &str = "directory";

/// The setting that holds the port HTTPS is served on: `443`.
pub const HTTPS: &str = "https";

/// The setting that holds the port that redirects to HTTPS: `80`.
pub const HTTP: &str = "http";

/// The setting that lists the names passed through, each on a line `name = host:port`: a
/// connection whose ClientHello names `name` is spliced, untouched, to the loopback address
/// `host:port`. Where it is not set, no name is passed through.
pub const PASS_THROUGH: &str = "pass-through";

/// Why `reverse-proxy` stopped, a connection ended, or an order failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A setting is not set.
    #[error("no setting `{0}`")]
    Unset(&'static str),
    /// A setting holds what its grammar refuses.
    #[error("invalid setting `{setting}`")]
    Setting {
        /// The setting.
        setting: &'static str,
        /// Why it is refused.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The log refused or failed a request.
    #[error(transparent)]
    Log(#[from] locket::Error),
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
    /// The address a name is passed through to cannot be connected to.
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
}

/// Returns `error` and each of its causes, joined by `: `.
fn report(error: &dyn std::error::Error) -> String {
    let mut report = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        report.push_str(": ");
        report.push_str(&cause.to_string());
        source = cause.source();
    }
    report
}

/// The component's settings.
#[derive(Debug)]
struct Settings {
    /// The host the edge runs on.
    host: String,
    key: Key,
    directory: String,
    ports: Ports,
    passed: BTreeMap<String, SocketAddr>,
}

impl Settings {
    /// Reads the settings.
    fn read() -> Result<Settings, Error> {
        let passed = match store::get(PASS_THROUGH).map_err(unavailable)? {
            Some(value) => {
                passed::passed(&value).map_err(|source| invalid(PASS_THROUGH, source))?
            }
            None => BTreeMap::new(),
        };
        Ok(Settings {
            host: setting(locket::setting::HOST)?,
            key: parsed(locket::setting::KEY)?,
            directory: setting(DIRECTORY)?,
            ports: Ports {
                https: parsed(HTTPS)?,
                http: parsed(HTTP)?,
            },
            passed,
        })
    }
}

/// Returns the setting `name`.
fn setting(name: &'static str) -> Result<String, Error> {
    store::get(name)
        .map_err(unavailable)?
        .ok_or(Error::Unset(name))
}

/// Returns the setting `name`, parsed.
fn parsed<T>(name: &'static str) -> Result<T, Error>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    setting(name)?
        .parse()
        .map_err(|source| invalid(name, source))
}

/// Returns the refusal of the setting `name`, for `source`.
fn invalid(name: &'static str, source: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Setting {
        setting: name,
        source: Box::new(source),
    }
}

/// Returns the error of `wasi:config` as a request that may be sent again.
fn unavailable(error: store::Error) -> Error {
    match error {
        store::Error::Upstream(message) | store::Error::Io(message) => {
            locket::Error::Retry(message).into()
        }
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

/// The component: it exports `wasi:cli/run` and `locket:keyvalue/watcher`.
struct ReverseProxy;

impl run::Guest for ReverseProxy {
    async fn run() -> Result<(), ()> {
        let error = match serve().await {
            Ok(never) => match never {},
            Err(error) => error,
        };
        eprintln!("reverse-proxy stopped: {}", report(&error));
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

/// Serves the ports and holds the certificates until the edge stops.
async fn serve() -> Result<Infallible, Error> {
    let settings = Settings::read()?;
    let certificates = Arc::new(Certificates::default());
    let edge = Rc::new(Edge::new(
        tls::config(Arc::clone(&certificates))?,
        settings.passed.clone(),
    ));
    let controller = Rc::new(Controller {
        host: settings.host.clone(),
        key: settings.key,
        directory: settings.directory,
        passed: settings.passed,
        certificates,
        edge: Rc::clone(&edge),
        account: RefCell::new(None),
        state: RefCell::new(State::new(&settings.host)),
    });
    let (sender, woken) = mpsc::unbounded();
    WAKE.set(sender).expect("an instance runs once");
    let served = pin!(edge.serve(settings.ports));
    match futures::future::select(served, pin!(controller.reconcile(woken))).await {
        Either::Left((stopped, _)) => Err(stopped),
        Either::Right((never, _)) => match never {},
    }
}

/// The certificates' controller: it converges this edge's TLS and its certificates on the topic
/// on the declaration's names.
#[derive(Debug)]
struct Controller {
    /// The host the edge runs on, whose certificates it serves and orders.
    host: String,
    key: Key,
    directory: String,
    passed: BTreeMap<String, SocketAddr>,
    certificates: Arc<Certificates>,
    edge: Rc<Edge>,
    /// The account at the directory, once made.
    account: RefCell<Option<Rc<Acme>>>,
    state: RefCell<State>,
}

impl Controller {
    /// Reconciles each time it is woken, a name falls due, or [`LEASE`] passes; after a failure,
    /// again after [`plan::backoff`].
    async fn reconcile(self: Rc<Self>, mut woken: UnboundedReceiver<()>) -> Infallible {
        let mut failures: u32 = 0;
        loop {
            let wake = match self.round().await {
                Ok(wake) => {
                    failures = 0;
                    wake
                }
                Err(error) => {
                    eprintln!("certificates not reconciled: {}", report(&error));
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

    /// Reads the declaration and the certificates; serves this edge's, answers the challenge of
    /// each name it serves that the plan names, removes its certificates no name needs, and begins
    /// each order due. Returns when the next name falls due.
    async fn round(self: &Rc<Self>) -> Result<Option<u64>, Error> {
        let declaration = declaration().await?;
        let names = declaration
            .as_ref()
            .map(|declaration| plan::names(declaration, &self.passed));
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
        self.edge
            .sign_in(declaration.as_ref().and_then(forward::sign_in));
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
            eprintln!("certificate of {name} not served: {}", report(&error));
        }
        for (name, chain) in plan.order {
            wit_bindgen::spawn_local(Rc::clone(self).obtain(name, chain));
        }
        for name in plan.remove {
            topic.delete(&self.held(name)).await?;
        }
        Ok(plan.wake)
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
            eprintln!("certificate of {name} not obtained: {}", report(error));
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
        let key = self.key.certificate(name);
        Ok(Some(pending.finish(name, &key).await?))
    }

    /// Returns the account at the directory, made the first time.
    async fn account(&self) -> Result<Rc<Acme>, Error> {
        if let Some(account) = self.account.borrow().clone() {
            return Ok(account);
        }
        let account = Rc::new(Acme::new(&self.directory, self.key.account(&self.directory)).await?);
        *self.account.borrow_mut() = Some(Rc::clone(&account));
        Ok(account)
    }
}

/// Returns the newest declaration on `locket:declaration@1`; `None` where it holds none.
async fn declaration() -> Result<Option<Declaration>, Error> {
    let Some(signed) = Topic::<Signed>::open().await?.newest().await? else {
        return Ok(None);
    };
    Ok(Some(locket::decode(&signed.declaration)?))
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`ReverseProxy`].
mod bindings {
    #![allow(unsafe_code)]

    use super::ReverseProxy;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:reverse-proxy-component/reverse-proxy",
        with: {
            "locket:keyvalue/store@0.1.0": ::locket::guest::keyvalue::store,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:sockets/types@0.3.2": ::wasip3::sockets::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:http/handler@0.3.2": generate,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(ReverseProxy with_types_in self);
}
