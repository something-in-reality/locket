//! The network a simulation's kernels reach through `wasi:sockets` ([`Net`], as the
//! [`kernel::Network`] of each place, [`Reach`]), DNS ([`Dns`]), and
//! the internet's services: the vendors' APIs and the ACME directory, served over TLS and
//! HTTP/1.1 at [`SERVICES`] ([`Internet`]).
//!
//! [`Net`] is in memory. Each machine of the simulation is a place on it with its own addresses
//! and its own loopback; a connection to an address reaches the place that has it, a connection
//! to an address no place has reaches the internet, and a connection to a loopback address
//! reaches the connecting place. A connection is a `tokio::io::duplex` pair, so no byte waits on a
//! real socket.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::io::{self, Cursor};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Weak};

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use http_body_util::{BodyExt as _, Full};
use hyper_util::rt::TokioIo;
use kernel::{Connection, Listener};
use parking_lot::Mutex;
use rustls::ServerConfig;
use schema::Name;
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use wasmtime_wasi::HostWallClock as _;

use crate::acme::{ACME, Directory};
use crate::hosts::Hosts;
use crate::tasks::Tasks;
use crate::vendors::{Cloudflare, Failures, Github, Google, Read, Vendor as _, read};

/// The address that a name served by a stand-in resolves to if no other is configured. It is
/// in TEST-NET-1 (RFC 5737) and is not a local address. The internet's services listen on it, as
/// on every address no machine of the simulation has.
pub const SERVICES: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

/// The place of the machine the command runs on.
pub(crate) const OPERATOR: &str = "operator";

/// The address of the machine the command runs on, in TEST-NET-2.
pub(crate) const OPERATING: IpAddr = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));

/// The place of the internet's services on the network.
pub(crate) const INTERNET: &str = "internet";

/// The names the internet's services answer at [`SERVICES`], each on port 443.
const SERVED: [&str; 4] = [
    ACME,
    "api.cloudflare.com",
    "api.github.com",
    "*.googleapis.com",
];

/// The number of bytes a connection buffers in each direction.
const BUFFERED: usize = 64 * 1024;

/// The first port a place connects from.
const EPHEMERAL: u16 = 49_152;

/// The stand-ins for the services a kernel connects to on the internet.
#[derive(Debug)]
pub struct Vendors {
    /// DNS.
    pub dns: Mutex<Dns>,
    /// The Cloudflare account.
    pub cloudflare: Mutex<Cloudflare>,
    /// The Google Cloud projects.
    pub google: Mutex<Google>,
    /// GitHub.
    pub github: Mutex<Github>,
    /// The ACME directory.
    pub acme: Arc<Directory>,
}

/// The stand-in for DNS. A name resolves to the addresses configured for it; otherwise
/// to [`SERVICES`] if a stand-in serves it; and otherwise to the addresses of its `A` and `AAAA`
/// records in the zones of the Cloudflare account, as the locket's providers write them. It also
/// records each connection the internet's services accepted.
#[derive(Debug, Default)]
pub struct Dns {
    /// The addresses of each name configured, which take the place of any other.
    pub names: BTreeMap<String, Vec<IpAddr>>,
    /// Each connection the internet's services accepted, in order, as the name its ClientHello
    /// asked for and the address it was sent to.
    pub sent: Vec<(String, SocketAddr)>,
}

impl Vendors {
    /// Returns the stand-ins with `acme` as the ACME directory, and empty accounts whose vendors
    /// draw their failures from `seed`.
    #[must_use]
    pub fn new(seed: u64, acme: Directory) -> Vendors {
        Vendors {
            dns: Mutex::default(),
            cloudflare: Mutex::new(Cloudflare {
                failures: Failures::new(seed, "cloudflare"),
                ..Cloudflare::default()
            }),
            google: Mutex::new(Google {
                failures: Failures::new(seed, "google"),
                ..Google::default()
            }),
            github: Mutex::new(Github {
                failures: Failures::new(seed, "github"),
                ..Github::default()
            }),
            acme: Arc::new(acme),
        }
    }

    /// Returns the vendors' stand-ins, which have the accounts that `locket` configures, contain what
    /// `reads` read of them, in order, and accept each vendor's token in `tokens`, with the ACME
    /// directory `acme`; and each URI, without its query, whose response the stand-ins do not model.
    #[must_use]
    pub fn observed(
        acme: Directory,
        locket: &manifest::Locket,
        tokens: &BTreeMap<Name, String>,
        reads: &[Read],
    ) -> (Vendors, BTreeSet<String>) {
        let ((mut cloudflare, mut github, google), unmodelled) = read::entered(tokens, reads);
        for (vendor, accounts) in &locket.accounts {
            for account in accounts.keys() {
                match vendor.as_str() {
                    "cloudflare" => cloudflare.open(account),
                    "github" => github.open(account),
                    _ => {}
                }
            }
        }
        let vendors = Vendors {
            dns: Mutex::default(),
            cloudflare: Mutex::new(cloudflare),
            google: Mutex::new(google),
            github: Mutex::new(github),
            acme: Arc::new(acme),
        };
        (vendors, unmodelled)
    }

    /// Returns the addresses `name` resolves to on the internet: those configured for it
    /// ([`Dns::names`]); [`SERVICES`] for a name a stand-in serves; and otherwise the addresses of
    /// its records in the Cloudflare account's zones.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::NotFound`] if `name` resolves to nothing.
    pub fn resolve(&self, name: &str) -> io::Result<Vec<IpAddr>> {
        if let Some(addresses) = self.dns.lock().names.get(name) {
            return Ok(addresses.clone());
        }
        let addresses = match Vendor::of(name) {
            Some(_) => vec![SERVICES],
            None => self.cloudflare.lock().resolve(name),
        };
        if addresses.is_empty() {
            let unresolved = format!("`{name}` resolves to nothing");
            return Err(io::Error::new(io::ErrorKind::NotFound, unresolved));
        }
        Ok(addresses)
    }
}

/// The stand-in that serves a host.
enum Vendor {
    Acme,
    Cloudflare,
    Github,
    Google,
}

impl Vendor {
    /// Returns the stand-in that serves `host`, or `None` if no stand-in does.
    fn of(host: &str) -> Option<Vendor> {
        match host {
            ACME => Some(Vendor::Acme),
            "api.cloudflare.com" => Some(Vendor::Cloudflare),
            "api.github.com" => Some(Vendor::Github),
            host if host.ends_with(".googleapis.com") => Some(Vendor::Google),
            _ => None,
        }
    }
}

/// The network in memory: each place's addresses and listeners.
#[derive(Debug, Default)]
pub struct Net {
    places: Mutex<BTreeMap<String, Place>>,
    /// The number of ports places have connected or listened from.
    ephemeral: AtomicU16,
}

/// A machine on the network.
#[derive(Debug, Default)]
struct Place {
    addresses: BTreeSet<IpAddr>,
    /// Each listener, by the address it listens on: an unspecified address listens on each of
    /// the place's addresses of its family and on its family's loopback, as WASI's sockets do,
    /// whose IPv6 sockets are IPv6 alone.
    listeners: BTreeMap<(IpAddr, u16), mpsc::UnboundedSender<Connection>>,
}

impl Place {
    /// Returns the sender of the listener that a connection to `address` reaches, removing each
    /// listener that is closed.
    fn listener(&mut self, address: SocketAddr) -> Option<mpsc::UnboundedSender<Connection>> {
        self.listeners.retain(|_, sender| !sender.is_closed());
        let ip = address.ip().to_canonical();
        let reaches = |bound: IpAddr| {
            let family = bound.is_ipv4() == ip.is_ipv4();
            family
                && (bound.is_unspecified()
                    || bound == ip
                    || (bound.is_loopback() && ip.is_loopback()))
        };
        self.listeners
            .iter()
            .find(|((bound, port), _)| *port == address.port() && reaches(*bound))
            .map(|(_, sender)| sender.clone())
    }
}

impl Net {
    /// Sets the addresses of the place `place`, creating it.
    pub fn place(&self, place: &str, addresses: BTreeSet<IpAddr>) {
        let mut places = self.places.lock();
        places.entry(place.to_owned()).or_default().addresses = addresses;
    }

    /// Listens on `address` at `place`.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::AddrNotAvailable`] for an address the place does not have, and
    /// [`io::ErrorKind::AddrInUse`] for a port another listener of the place holds.
    pub fn listen(&self, place: &str, address: SocketAddr) -> io::Result<Listener> {
        let mut places = self.places.lock();
        let at = places.entry(place.to_owned()).or_default();
        let ip = address.ip().to_canonical();
        if !(ip.is_unspecified() || ip.is_loopback() || at.addresses.contains(&ip)) {
            return Err(io::ErrorKind::AddrNotAvailable.into());
        }
        let port = match address.port() {
            0 => self.port(),
            port => port,
        };
        at.listeners.retain(|_, sender| !sender.is_closed());
        let taken = at.listeners.keys().any(|(bound, used)| {
            let family = bound.is_ipv4() == ip.is_ipv4();
            *used == port
                && family
                && (*bound == ip || bound.is_unspecified() || ip.is_unspecified())
        });
        if taken {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        let (sender, accepted) = mpsc::unbounded_channel();
        at.listeners.insert((ip, port), sender);
        let accepted = futures::stream::unfold(accepted, |mut accepted| async move {
            let connection = accepted.recv().await?;
            Some((Ok(connection), accepted))
        });
        Ok(Listener {
            local: SocketAddr::new(address.ip(), port),
            accepted: accepted.boxed(),
        })
    }

    /// Connects from `place` to `address`.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::ConnectionRefused`] if nothing listens there.
    pub fn connect(&self, place: &str, address: SocketAddr) -> io::Result<Connection> {
        let mut places = self.places.lock();
        let ip = address.ip().to_canonical();
        let source = if ip.is_loopback() {
            ip
        } else {
            let from = places
                .get(place)
                .and_then(|at| at.addresses.first().copied());
            from.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        };
        let source = SocketAddr::new(source, self.port());
        let owner = places.iter().find(|(_, at)| at.addresses.contains(&ip));
        let owner = owner.map(|(name, _)| name.clone());
        let target = match owner {
            _ if ip.is_loopback() => places.get_mut(place),
            Some(name) => places.get_mut(&name),
            None => places.get_mut(INTERNET),
        };
        let refused = || io::Error::from(io::ErrorKind::ConnectionRefused);
        let sender = target
            .and_then(|at| at.listener(address))
            .ok_or_else(refused)?;
        let (near, far) = tokio::io::duplex(BUFFERED);
        sender
            .send(connection(far, address, source))
            .map_err(|_| refused())?;
        Ok(connection(near, source, address))
    }

    /// Returns the next port a place connects or listens from.
    fn port(&self) -> u16 {
        let next = self.ephemeral.fetch_add(1, Ordering::Relaxed);
        EPHEMERAL + next % (u16::MAX - EPHEMERAL)
    }
}

/// Returns the connection whose end `io` is at `local` and whose peer is at `peer`.
fn connection(io: DuplexStream, local: SocketAddr, peer: SocketAddr) -> Connection {
    let (received, sent) = tokio::io::split(io);
    Connection {
        local,
        peer,
        received: Box::new(received),
        sent: Box::new(sent),
    }
}

/// The network as one place sees it: the [`kernel::Network`] of the kernel of the place, whose
/// names resolve on the internet ([`Vendors::resolve`]).
#[derive(Debug, Clone)]
pub struct Reach {
    pub(crate) net: Arc<Net>,
    pub(crate) place: String,
    pub(crate) vendors: Arc<Vendors>,
}

impl kernel::Network for Reach {
    fn listen(&self, address: SocketAddr) -> io::Result<Listener> {
        self.net.listen(&self.place, address)
    }

    fn connect(&self, address: SocketAddr) -> BoxFuture<'static, io::Result<Connection>> {
        futures::future::ready(self.net.connect(&self.place, address)).boxed()
    }

    fn resolve(&self, name: &str) -> BoxFuture<'static, io::Result<Vec<IpAddr>>> {
        futures::future::ready(self.vendors.resolve(name)).boxed()
    }
}

/// The internet's services: each stand-in, at [`SERVICES`] on port 443. An instance created by
/// the Google stand-in joins its host, as the machine would when it boots.
#[derive(Clone)]
pub(crate) struct Internet {
    pub(crate) vendors: Arc<Vendors>,
    pub(crate) hosts: Weak<Hosts>,
    pub(crate) net: Arc<Net>,
}

impl Internet {
    /// Serves the stand-ins on port 443 of the internet's addresses, in `tasks`, each connection
    /// in a task of the simulation.
    ///
    /// # Panics
    ///
    /// Panics if the port is taken.
    pub(crate) fn serve(self, tasks: &Tasks) {
        self.net.place(INTERNET, BTreeSet::from([SERVICES]));
        let unspecified = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        let listener = self.net.listen(INTERNET, SocketAddr::new(unspecified, 443));
        let mut listener = listener.expect("the internet's port is free");
        let tls = Arc::new(self.vendors.acme.server(&SERVED));
        tasks.spawn(async move {
            while let Some(Ok(connection)) = listener.accepted.next().await {
                if let Some(hosts) = self.hosts.upgrade() {
                    let served = self.clone().connection(connection, Arc::clone(&tls));
                    hosts.tasks().spawn(async move {
                        served.await;
                        Ok(())
                    });
                }
            }
            Ok(())
        });
    }

    /// Serves one connection: TLS, then HTTP/1.1 requests, each answered by the stand-in for its
    /// host.
    async fn connection(self, connection: Connection, tls: Arc<ServerConfig>) {
        let io = tokio::io::join(connection.received, connection.sent);
        let Ok(stream) = TlsAcceptor::from(tls).accept(io).await else {
            return;
        };
        let name = stream.get_ref().1.server_name().unwrap_or_default();
        let sent = (name.to_owned(), connection.local);
        self.vendors.dns.lock().sent.push(sent);
        let service = hyper::service::service_fn(move |request| {
            let internet = self.clone();
            async move { Ok::<_, Infallible>(internet.respond(request).await) }
        });
        let served = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(stream), service)
            .await;
        drop(served);
    }

    /// Returns the response of the stand-in for the host of `request`, or `404 Not Found` if
    /// there is none.
    async fn respond(
        &self,
        request: http::Request<hyper::body::Incoming>,
    ) -> http::Response<Full<Bytes>> {
        let (mut parts, body) = request.into_parts();
        let body = body.collect().await.map(|body| body.to_bytes());
        let host = parts.headers.get(http::header::HOST);
        let host = host.and_then(|host| host.to_str().ok()).unwrap_or_default();
        let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
        if let Ok(uri) = format!("https://{host}{path}").parse() {
            parts.uri = uri;
        }
        let request = http::Request::from_parts(parts, body.unwrap_or_default());
        let answered = self.answer(&request).unwrap_or_else(|| {
            let mut response = http::Response::new(Bytes::new());
            *response.status_mut() = http::StatusCode::NOT_FOUND;
            response
        });
        answered.map(Full::new)
    }

    /// Returns the response of the stand-in for the host of `request`, or `None` if there is
    /// none.
    fn answer(&self, request: &http::Request<Bytes>) -> Option<http::Response<Bytes>> {
        let vendors = &self.vendors;
        let hosts = self.hosts.upgrade()?;
        let now = hosts.clock().now();
        match Vendor::of(request.uri().host()?)? {
            Vendor::Acme => Some(Arc::clone(&vendors.acme).answer(request, self, hosts.tasks())),
            Vendor::Cloudflare => {
                let mut cloudflare = vendors.cloudflare.lock();
                let answer = cloudflare.answer(request, now);
                Some(delivered(answer, request, cloudflare.failures_mut()))
            }
            Vendor::Github => {
                let mut github = vendors.github.lock();
                let answer = github.answer(request, now);
                Some(delivered(answer, request, github.failures_mut()))
            }
            Vendor::Google => {
                let mut google = vendors.google.lock();
                let instances = |google: &Google| -> Vec<String> {
                    let instances = google.compute.get("instances").into_iter().flatten();
                    instances.map(|(name, _)| name.clone()).collect()
                };
                let before = instances(&google);
                let answer = google.answer(request, now);
                let prefix = format!("{}-", hosts.locket());
                let after = instances(&google);
                let created = after.iter().filter(|instance| !before.contains(instance));
                for instance in created {
                    let host = instance.strip_prefix(&prefix).map(str::parse::<Name>);
                    if let (Some(Ok(host)), Some(disk)) = (host, google.boot(instance)) {
                        let esp = Cursor::new(crate::vendors::esp(disk));
                        hosts.joined(&host, crate::vendors::credential(esp));
                    }
                }
                Some(delivered(answer, request, google.failures_mut()))
            }
        }
    }
}

/// Returns `answer`, a vendor's answer to `request`, as the client receives it: `502 Bad Gateway`
/// where the vendor's `failures` lose the answer to a request it acted on, one that is not a read
/// and that it answered with success.
fn delivered(
    answer: http::Response<Bytes>,
    request: &http::Request<Bytes>,
    failures: &mut Failures,
) -> http::Response<Bytes> {
    let read = matches!(*request.method(), http::Method::GET | http::Method::HEAD);
    if !(answer.status().is_success() && failures.lost(read)) {
        return answer;
    }
    let mut lost = http::Response::new(Bytes::new());
    *lost.status_mut() = http::StatusCode::BAD_GATEWAY;
    lost
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the network with the places `a`, at 198.18.0.1, and `b`, at 198.18.0.2.
    fn net() -> Net {
        let net = Net::default();
        let at = |address: [u8; 4]| BTreeSet::from([IpAddr::from(address)]);
        net.place("a", at([198, 18, 0, 1]));
        net.place("b", at([198, 18, 0, 2]));
        net.place(INTERNET, at([192, 0, 2, 1]));
        net
    }

    /// Returns `text` as a socket address.
    fn address(text: &str) -> SocketAddr {
        text.parse().expect("a socket address")
    }

    #[tokio::test]
    async fn a_loopback_is_its_own_places_alone() {
        let net = net();
        let mut listener = net.listen("a", address("127.0.0.1:80")).expect("listens");
        let refused = net.connect("b", address("127.0.0.1:80")).map(|_| ());
        assert_eq!(
            refused.map_err(|error| error.kind()),
            Err(io::ErrorKind::ConnectionRefused)
        );
        let connected = net.connect("a", address("127.0.0.1:80")).expect("connects");
        let accepted = listener
            .accepted
            .next()
            .await
            .expect("one")
            .expect("accepted");
        assert_eq!(
            (accepted.peer, accepted.local),
            (connected.local, connected.peer)
        );
    }

    #[tokio::test]
    async fn an_address_reaches_its_place_and_any_other_the_internet() {
        let net = net();
        let mut b = net.listen("b", address("0.0.0.0:443")).expect("listens");
        let mut internet = net
            .listen(INTERNET, address("0.0.0.0:443"))
            .expect("listens");
        let connected = net
            .connect("a", address("198.18.0.2:443"))
            .expect("connects");
        let accepted = b.accepted.next().await.expect("one").expect("accepted");
        assert_eq!(accepted.peer.ip(), IpAddr::from([198, 18, 0, 1]));
        assert_eq!(connected.peer, address("198.18.0.2:443"));
        net.connect("a", address("203.0.113.9:443"))
            .expect("connects");
        let elsewhere = internet
            .accepted
            .next()
            .await
            .expect("one")
            .expect("accepted");
        assert_eq!(elsewhere.local, address("203.0.113.9:443"));
    }

    #[test]
    fn a_port_is_held_by_one_listener_of_a_place() {
        let net = net();
        let _held = net.listen("a", address("0.0.0.0:443")).expect("listens");
        let taken = net.listen("a", address("198.18.0.1:443")).map(|_| ());
        assert_eq!(
            taken.map_err(|error| error.kind()),
            Err(io::ErrorKind::AddrInUse)
        );
        let unheld = net.listen("a", address("198.18.0.9:80")).map(|_| ());
        assert_eq!(
            unheld.map_err(|error| error.kind()),
            Err(io::ErrorKind::AddrNotAvailable)
        );
        assert!(net.listen("b", address("0.0.0.0:443")).is_ok());
    }

    #[test]
    fn an_ipv6_listener_holds_and_reaches_ipv6_alone_as_wasi_sockets_do() {
        let net = net();
        let _ipv6 = net.listen("a", address("[::]:443")).expect("listens");
        let refused = net.connect("b", address("198.18.0.1:443")).map(|_| ());
        assert_eq!(
            refused.map_err(|error| error.kind()),
            Err(io::ErrorKind::ConnectionRefused)
        );
        assert!(net.listen("a", address("0.0.0.0:443")).is_ok());
    }
}
