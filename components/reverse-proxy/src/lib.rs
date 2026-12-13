//! `reverse-proxy`: TLS, certificates, routing by hostname, and forwarding of module hostnames.
//!
//! On an edge (a host listed in the declaration's `edges`), the component listens on the ports
//! configured by the settings [`HTTPS`] and [`HTTP`], and on each public port listed in a host's
//! `hostnames`, on every IPv4 and IPv6 address. It routes each connection by the declaration's
//! hostnames ([`routes`]). For an app's hostname, TLS is terminated and each request is sent to
//! the imported `wasi:http/handler`, which the kernel links to the component that owns the
//! hostname. For a module's hostname, the connection is forwarded behind a PROXY protocol header
//! to the module's port on its host, through the `reverse-proxy` of that host if it is a
//! different host. For the relay's hostname, the connection is passed to the relay. The HTTP port
//! redirects to HTTPS. On every host, the exported `wasi:http/handler` responds to an edge's
//! `CONNECT` for a hostname of that host ([`connect`]).
//!
//! `run` subscribes to `locket:declaration@3`, and once the declaration lists the host as an
//! edge, follows `locket:certificate@3` and `locket:order@2`. On each change of a topic, and when
//! the plan's next decision is due, it computes [`plan::plan`] over the current tables, each
//! including every event this edge appended, and applies the result. It serves its own
//! certificate for each name it terminates and for the relay's name, responds to the challenge of
//! every edge's order for a name it serves, writes the relay's certificate, removes its
//! certificates that no name needs, and takes the order for each name that needs a certificate,
//! by an append conditional on that name's newest order. A taken order is run over ACME, against
//! the directory configured by the setting [`ACME`], within [`ORDERING`](plan::ORDERING). Its
//! TLS-ALPN-01 challenge is published and marked ready once this edge responds to it; the issued
//! certificate is published and the end of the order is recorded. The key of each certificate is
//! the component's key named by the certificate's name, which signs through `locket:identity`;
//! the keys of the ACME account and of the relay certificate are settings ([`key`]).
//!
//! If the locket configures a relay, with the setting
//! [`RELAY`](locket::schema::setting::RELAY), the edge writes the relay's certificate into its
//! state directory and responds to the relay's admission requests on the loopback port configured
//! by the setting [`RELAY_ACCESS`] ([`relay`]).

mod acme;
mod connect;
mod edge;
mod forward;
mod key;
mod plan;
mod proxy;
mod relay;
mod routes;
mod timer;
mod tls;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bindings::exports::wasi::cli::run;
use bindings::exports::wasi::http::handler;
use futures::channel::mpsc;
use futures::{FutureExt as _, StreamExt as _};

use locket::schema::certificate::{Certificate, Order, OrderError, OrderStage};
use locket::schema::declaration::Declaration;
use locket::schema::identity::{Id, Locket};
use locket::schema::log::{Conflict, Offset, When};
use locket::schema::{Hostname, Name, Report};
use locket::{Declarations, Followed, Topic, optional_setting, setting};
use tokio::sync::watch;
use wasip3::clocks::system_clock;
use wasip3::http::types::{ErrorCode, Request, Response};

use acme::Acme;
use edge::{Edge, Ports};
use key::Named;
use relay::{Admitted, Relay};
use routes::Routes;
use rustls::pki_types::PrivatePkcs8KeyDer;
use timer::within;
use tls::Certificates;

/// The setting that contains the URL of the ACME directory to order certificates from.
const ACME: &str = "acme";

/// The setting that contains the port HTTPS is served on: `443`.
const HTTPS: &str = "https";

/// The setting that contains the port that redirects to HTTPS: `80`.
const HTTP: &str = "http";

/// The setting that contains the loopback address the relay serves HTTPS on, to which a
/// connection for the relay's name is passed: `127.0.0.1:7843`.
const RELAY_HTTPS: &str = "relay-https";

/// The setting that contains the loopback port on which the relay's admission requests are
/// answered: `7844`.
const RELAY_ACCESS: &str = "relay-access";

/// The file that contains the relay's certificate chain, in the component's state directory.
const RELAY_CHAIN: &str = "relay-chain.pem";

/// The file that contains the private key of the relay's certificate, in the component's state
/// directory.
const RELAY_KEY: &str = "relay-key.pem";

/// The reason `reverse-proxy` stopped, a connection ended, or an order failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The host is no longer an edge.
    #[error("host is no longer an edge")]
    Unedged,
    /// A request to locket failed: a setting, the log, or the declaration.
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
    /// The client ended the connection. It closed or reset it, sent something that is not a
    /// ClientHello, TLS or HTTP, presented a name the edge does not serve, or missed a deadline;
    /// or a connection forwarded to a module's port was closed at either end after both sides
    /// were connected.
    #[error("client closed the connection")]
    Client(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A connection failed on the edge or upstream: a module's port or another host was
    /// unreachable or rejected it, the handler's response failed, a key failed to sign in a
    /// handshake, a PROXY header failed, or a listener ended.
    #[error("connection failed")]
    Connection(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The server's TLS cannot be configured, or a certificate chain is not PEM.
    #[error("TLS error")]
    Tls(#[from] rustls::Error),
    /// A key does not sign for a certificate.
    #[error("certificate rejected")]
    Unsigned(#[source] rustls::Error),
    /// A step of an order failed: the directory, the challenge, the request, or its deadline.
    #[error("{step} failed")]
    Order {
        /// The step.
        step: &'static str,
        /// Why.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// Another edge took over the name of an order of this edge after the order's lease ended.
    #[error("another edge took the order for {0}")]
    Taken(Hostname),
}

impl Error {
    /// Returns whether the operation may succeed if retried unchanged: a transient request to
    /// locket, or a port in use by another socket.
    pub(crate) fn is_transient(&self) -> bool {
        use wasip3::sockets::types::ErrorCode;
        match self {
            Error::Locket(error) => error.is_transient(),
            Error::Listen { source, .. } => matches!(source, ErrorCode::AddressInUse),
            _ => false,
        }
    }

    /// Returns [`Error::Client`] of `source`.
    pub(crate) fn client(source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
        Error::Client(source.into())
    }

    /// Returns [`Error::Connection`] of `source`.
    pub(crate) fn connection(source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
        Error::Connection(source.into())
    }
}

/// Returns a closure that creates an [`Error::Order`] for `step` from its cause.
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
    /// The locket's relay, if one is configured.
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

/// Returns the wall-clock time in milliseconds since the Unix epoch, the unit of the log's times.
fn now() -> u64 {
    let now = system_clock::now();
    let seconds = u64::try_from(now.seconds).unwrap_or(0);
    seconds.saturating_mul(1000) + u64::from(now.nanoseconds / 1_000_000)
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
    /// Responds to an edge's `CONNECT` for a name of this host ([`connect::answer`]), according
    /// to the newest declaration read by `run`.
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let host: Name = setting(locket::schema::setting::HOST)
            .map_err(|error| ErrorCode::InternalError(Some(error.to_string())))?;
        connect::answer(request, &host, locket::declaration().as_deref()).await
    }
}

/// Subscribes to the declaration and waits until it lists this host as an edge, then follows the
/// certificates and orders, serves the edge's ports, and reconciles until a listener ends, a
/// subscription ends, or the host is no longer an edge.
async fn serve() -> Result<Infallible, Error> {
    let settings = Settings::read()?;
    let mut declarations = locket::declarations().await?;
    while !edges(&declarations.next().await?, &settings.host) {}
    let certified = Topic::<Certificate>::new().follow().await?;
    let ordered = Topic::<Order>::new().follow().await?;
    let certificates = Arc::new(Certificates::default());
    let (ended, mut listeners) = mpsc::unbounded();
    let edge = Rc::new(Edge::new(
        tls::config(Arc::clone(&certificates))?,
        settings.ports,
        ended,
    ));
    let admitted = Rc::new(Admitted::new(settings.locket));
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
        certified: Cell::new(None),
        ordered: Cell::new(None),
        answered: watch::Sender::new(Offset::default()),
    });
    let ended = async move {
        match listeners.next().await {
            Some(ended) => ended,
            None => std::future::pending().await,
        }
    };
    let reconciled = async move {
        let ended = controller.reconcile(declarations, certified, ordered);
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
fn edges(declaration: &Declaration, host: &Name) -> bool {
    declaration.edges.contains(host)
}

/// The edge's controller. It reconciles the edge's routes, its TLS, the relay's certificate and
/// admission, and its certificates with the declaration and the topics, as [`plan::plan`]
/// decides. Its other fields record what it has created; they are not inputs to the plan.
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
    /// The account at the directory, once created.
    account: RefCell<Option<Rc<Acme>>>,
    /// The newest offset in the certificates topic at which this edge appended or was rejected.
    certified: Cell<Option<Offset>>,
    /// The newest offset in the orders topic at which this edge appended or was rejected.
    ordered: Cell<Option<Offset>>,
    /// The end of the orders table whose challenges the edge responds to.
    answered: watch::Sender<Offset>,
}

impl Controller {
    /// Reconciles on each declaration from `declarations`, on each change of `certified` and
    /// `ordered`, and when the plan's next decision is due; each time over tables that contain
    /// every offset this edge appended to them.
    ///
    /// # Errors
    ///
    /// Returns the error that ended a subscription, a rejected append, or [`Error::Unedged`]
    /// once the host is no longer an edge.
    async fn reconcile(
        self: Rc<Self>,
        mut declarations: Declarations,
        mut certified: Followed<Certificate>,
        mut ordered: Followed<Order>,
    ) -> Result<Infallible, Error> {
        loop {
            if let Some(appended) = self.certified.get() {
                certified.reach(appended).await?;
            }
            if let Some(appended) = self.ordered.get() {
                ordered.reach(appended).await?;
            }
            let wake = self.round(certified.table(), ordered.table()).await?;
            let wait = wake.map(|wake| Duration::from_millis(wake.saturating_sub(now())));
            let due = async {
                match wait {
                    Some(wait) => locket::sleep(wait).await,
                    None => std::future::pending().await,
                }
            };
            futures::select! {
                declaration = declarations.next().fuse() => drop(declaration?),
                changed = certified.changed().fuse() => changed?,
                changed = ordered.changed().fuse() => changed?,
                () = due.fuse() => {},
            }
        }
    }

    /// Routes the edge's ports by the newest declaration, serves the certificates and responds to
    /// the challenges listed by [`plan::plan`], writes the relay's certificate, removes the
    /// certificates that no name needs, and takes each due order, running each taken order as a
    /// separate task. Returns the time at which the plan's next decision is due.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unedged`] if the declaration no longer lists the host as an edge, and an
    /// error if the log rejects an append.
    async fn round(
        self: &Rc<Self>,
        certificates: &locket::schema::log::Table<Certificate>,
        orders: &locket::schema::log::Table<Order>,
    ) -> Result<Option<u64>, Error> {
        let declaration = locket::declaration();
        let declaration = declaration.filter(|declaration| edges(declaration, &self.host));
        let declaration = declaration.ok_or(Error::Unedged)?;
        let relay = self
            .relay
            .as_ref()
            .map(|relay| (relay.name.as_str(), relay.address));
        let routes = Routes::new(Some(&declaration), &self.host, self.ports, relay);
        let names = routes.certified();
        self.admitted.declare(&declaration);
        self.edge.route(routes);
        let plan = plan::plan(
            &declaration,
            &names,
            &self.host,
            certificates,
            orders,
            now(),
        );
        // The relay serves its own certificate: a connection for its name is passed to it
        // untouched.
        let (relayed, terminated): (BTreeMap<_, _>, BTreeMap<_, _>) =
            (plan.serve.into_iter()).partition(|(name, _)| self.relays(name));
        for (name, error) in self.certificates.hold(&terminated, &plan.answer) {
            eprintln!("certificate of {name} not served: {}", Report::new(&error));
        }
        self.answered.send_replace(orders.end());
        if let Some(chain) = relayed.into_values().next()
            && let Err(error) = self.write(chain).await
        {
            eprintln!("relay's certificate not written: {}", Report::new(&error));
        }
        for key in plan.remove {
            let topic = Topic::<Certificate>::new();
            let removed = self.append(&self.certified, "certificate's removal", || async {
                topic.delete(&key).await.map(Ok)
            });
            let _ = removed.await?;
        }
        for (taken, when) in plan.take {
            let topic = Topic::<Order>::new();
            let take = self.append(&self.ordered, "order's take", || {
                topic.set_when(&taken, when)
            });
            if let Ok(offset) = take.await? {
                wit_bindgen::spawn_local(Rc::clone(self).obtain(taken, offset));
            }
        }
        Ok(plan.wake)
    }

    /// Appends by calling `put`, retrying after each transient failure, and records in
    /// `appended` the offset of the append, or the offset of the newest event of its key if its
    /// condition did not hold, so the next round reads a table that contains it.
    ///
    /// # Errors
    ///
    /// Returns the first failure that is not transient.
    async fn append<F, A>(
        &self,
        appended: &Cell<Option<Offset>>,
        what: &str,
        put: F,
    ) -> Result<Result<Offset, Conflict>, Error>
    where
        F: FnMut() -> A,
        A: Future<Output = locket::schema::Result<Result<Offset, Conflict>>>,
    {
        let transient = locket::schema::Error::is_transient;
        let put = locket::retry(what, transient, put).await?;
        let reached = match put {
            Ok(offset) => Some(offset),
            Err(conflict) => conflict.newest,
        };
        appended.set(appended.get().max(reached));
        Ok(put)
    }

    /// Writes the relay's certificate `chain` if it differs from the one last written.
    async fn write(&self, chain: String) -> Result<(), Error> {
        if self.written.borrow().as_ref() == Some(&chain) {
            return Ok(());
        }
        relay::write(&chain, &key::held(key::RELAY)?).await?;
        *self.written.borrow_mut() = Some(chain);
        Ok(())
    }

    /// Runs `taken`, the order this edge took at `offset`, within
    /// [`ORDERING`](plan::ORDERING). Publishes the issued certificate, and records how the order
    /// ended if it is still the name's newest order.
    async fn obtain(self: Rc<Self>, taken: Order, offset: Offset) {
        let name = taken.name.clone();
        let mut held = offset;
        let ordered = within(plan::ORDERING, self.order(&taken, &mut held)).await;
        let ordered = ordered.map_err(order("order")).and_then(|ordered| ordered);
        let ended = match ordered {
            Ok(chain) => self.publish(&name, chain).await,
            Err(Error::Taken(_)) => return,
            Err(error) => Err(error),
        };
        if let Err(error) = &ended {
            eprintln!("certificate of {name} not obtained: {}", Report::new(error));
        }
        let done = Order {
            stage: OrderStage::Done(
                ended.map_err(|error| OrderError(Report::new(&error).to_string())),
            ),
            ..taken
        };
        let topic = Topic::<Order>::new();
        let recorded = self.append(&self.ordered, "order's end", || {
            topic.set_when(&done, When::At(held))
        });
        if let Err(error) = recorded.await {
            eprintln!("order of {name} not recorded: {}", Report::new(&error));
        }
    }

    /// Orders the certificate for the name of `taken`, an order of this edge whose newest event
    /// is at `held`. Begins the order at the directory, publishes its challenge, and finishes the
    /// order once this edge responds to the challenge. Returns the issued chain.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Taken`] if the name's newest order belongs to another edge, and the error
    /// of any step that failed.
    async fn order(&self, taken: &Order, held: &mut Offset) -> Result<String, Error> {
        let name = &taken.name;
        let pending = self.account().await?.order(name).await?;
        let challenged = Order {
            stage: OrderStage::Challenged {
                digest: pending.digest(),
            },
            ..taken.clone()
        };
        let topic = Topic::<Order>::new();
        let after = When::At(*held);
        let published = self.append(&self.ordered, "order's challenge", || {
            topic.set_when(&challenged, after)
        });
        *held = published.await?.map_err(|_| Error::Taken(name.clone()))?;
        let at = *held;
        let mut answered = self.answered.subscribe();
        let reached = answered.wait_for(|end| *end > at).await;
        drop(reached.expect("the controller holds the sender of what it answers"));
        if self.relays(name) {
            pending.finish(name, &key::held(key::RELAY)?).await
        } else {
            pending.finish(name, &Named::new(name)?).await
        }
    }

    /// Publishes this edge's certificate `chain` for `name`.
    ///
    /// # Errors
    ///
    /// Returns an error if the log rejects the append.
    async fn publish(&self, name: &Hostname, chain: String) -> Result<(), Error> {
        let certificate = Certificate {
            host: self.host.clone(),
            name: name.clone(),
            chain,
        };
        let topic = Topic::<Certificate>::new();
        let published = self.append(&self.certified, "certificate", || async {
            topic.set(&certificate).await.map(Ok)
        });
        published.await.map(drop)
    }

    /// Returns whether `name` is the relay's name, whose certificate key is stored in a setting.
    fn relays(&self, name: &str) -> bool {
        (self.relay.as_ref()).is_some_and(|relay| relay.name.eq_ignore_ascii_case(name))
    }

    /// Returns the account at the ACME directory, creating it on the first call.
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
        // `wasi:http/handler`: the call blocks the task until the kernel responds. `locket`'s
        // binding of `locket:identity` is async, so the component binds `key` and `sign` itself.
        sync: [
            "import:locket:identity/identity@1.0.0#key",
            "import:locket:identity/identity@1.0.0#sign",
        ],
    });

    export!(ReverseProxy with_types_in self);
}
