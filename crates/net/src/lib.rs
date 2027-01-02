//! The network of a locket: the state of its hosts, the log between them, and streams of other
//! protocols.
//!
//! [`Net`] is the connection of a machine to the others. Its [`log`](Net::log) is that of another
//! host, and [`serve`](Net::serve) serves the log of this one. A [`stream`](Net::stream) carries
//! another [`Protocol`]. On a host, [`follow`](Net::follow) keeps the [`State`] of the hosts, which
//! determines whose connections the host accepts.
//!
//! # Examples
//!
//! The log host serves its log and accepts logins:
//!
//! ```no_run
//! use locket_core::{Author, Log, PublicKey, SecretKey};
//! use locket_net::{Net, Protocol, Public, Stream};
//!
//! # async fn start_session(peer: Author, protocol: Protocol, stream: Stream) {}
//! async fn run<L: Log + 'static, F: Future<Output = L> + Send + 'static>(
//!     key: SecretKey,
//!     locket: PublicKey,
//!     log: impl Fn(Author) -> F + Send + Sync + 'static,
//! ) -> Result<(), Box<dyn std::error::Error>> {
//!     let net = Net::host(key, locket, Public::default()).await?;
//!     let router = net.serve(Some(log), start_session);
//!     net.online().await;
//!     # std::future::pending::<()>().await;
//!     router.shutdown().await?;
//!     Ok(())
//! }
//! ```
//!
//! The user's machine reads the log:
//!
//! ```no_run
//! use locket_core::{Key, Log, PublicKey, SecretKey};
//! use locket_net::{Net, Public};
//!
//! async fn print(locket: SecretKey, log_host: PublicKey) -> Result<(), Box<dyn std::error::Error>> {
//!     let log = Net::locket(locket, Public::default()).await?.log(log_host);
//!     for event in log.read(&[Key::ALL], None).await.events {
//!         println!("{} {}", event.position, event.key);
//!     }
//!     Ok(())
//! }
//! ```

mod client;
mod mdns;
mod server;
mod state;
mod wire;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    pin::pin,
    sync::{Arc, PoisonError},
    time::Duration,
};

use futures::{FutureExt, StreamExt, future::join_all, stream::FuturesUnordered};
use iroh::{
    Endpoint, RelayConfig, RelayUrl, TransportAddr, Watcher,
    address_lookup::{
        AddrFilter, DnsAddressLookup, PkarrPublisher, PkarrPublisherBuilder, PkarrResolver,
    },
    endpoint::{
        BindOpts, Builder, Connection, QuicTransportConfig, RecvStream, SendStream,
        WeakConnectionHandle,
        presets::{self, Preset},
    },
    protocol::Router,
};
use locket_core::{Author, HostName, Log, PublicKey, SecretKey, relay_token};
use tokio::{
    io::Join,
    net::TcpStream,
    sync::{Mutex, SetOnce, watch},
    time::{sleep, timeout},
};

use crate::{client::Client, server::Handler, wire::Call};

pub use iroh::endpoint::BindError;
pub use state::{RELAY, State};
pub use wire::Protocol;

/// The streams that a peer can have open on a connection. They are more than the 1,024 visitors whose
/// requests and WebSockets a host can pass on, since the log would wait for them.
const STREAMS: u32 = 2048;

/// The relays and the address lookup that iroh's maintainers run, and mDNS in the local network.
#[derive(Clone, Copy, Debug, Default)]
pub struct Public {
    /// The UDP port at which others reach this machine from outside, if there is one. Its public
    /// addresses are then published beside its relay.
    pub port: Option<u16>,
}

impl Preset for Public {
    fn apply(self, builder: Builder) -> Builder {
        let builder = presets::N0.apply(builder).clear_address_lookup();
        self.publish(builder, PkarrPublisher::n0_dns())
            .address_lookup(PkarrResolver::n0_dns())
            .address_lookup(DnsAddressLookup::n0_dns())
            .address_lookup(mdns::Builder)
    }
}

impl Public {
    /// Publishes the relay of the machine, which is all that `publisher` does by itself, and its public
    /// addresses at the port.
    // r[address.published]
    fn publish(self, builder: Builder, publisher: PkarrPublisherBuilder) -> Builder {
        let Some(port) = self.port else { return builder.address_lookup(publisher) };
        let is_published = move |address: &&TransportAddr| match address {
            TransportAddr::Ip(address) => address.port() == port && is_public(address.ip()),
            address => address.is_relay(),
        };
        let filter = AddrFilter::new(move |all| {
            Cow::Owned(all.iter().filter(is_published).cloned().collect())
        });
        // A machine can have no IPv6.
        let optional = BindOpts::default().set_is_required(false);
        builder
            .address_lookup(publisher.addr_filter(filter))
            .bind_addr((Ipv4Addr::UNSPECIFIED, port))
            .and_then(|builder| {
                builder.bind_addr_with_opts((Ipv6Addr::UNSPECIFIED, port), optional)
            })
            .expect("a port makes a valid address")
    }
}

/// Returns whether an address is one of the internet, and not of a local network or a provider.
fn is_public(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(it) => {
            let is_shared = it.octets()[0] == 100 && it.octets()[1] & 0xc0 == 64;
            let is_local = it.is_private() || it.is_loopback() || it.is_link_local() || is_shared;
            !(is_local || it.is_unspecified() || it.is_multicast() || it.is_broadcast())
        }
        // https://www.iana.org/assignments/ipv6-address-space
        IpAddr::V6(it) => it.segments()[0] & 0xe000 == 0x2000,
    }
}

/// The connection of a machine to the hosts of its locket.
///
/// It is an iroh endpoint. Clones share it.
#[derive(Clone, Debug)]
pub struct Net {
    endpoint: Endpoint,
    /// The key that signs the proof of each connection.
    key: SecretKey,
    /// The public key of the locket.
    locket: PublicKey,
    /// The connections to other machines of the locket.
    connections: Arc<std::sync::Mutex<Vec<WeakConnectionHandle>>>,
    /// The connections that this machine has opened, by their hosts.
    opened: Arc<Mutex<Opened>>,
    state: Arc<SetOnce<watch::Sender<State>>>,
    hosts: watch::Sender<BTreeMap<HostName, usize>>,
}

type Opened = HashMap<PublicKey, Arc<Mutex<Option<Connection>>>>;

/// The bytes of another protocol, in both directions.
pub type Stream = Join<RecvStream, SendStream>;

impl Net {
    /// Connects a host of the locket `locket`. Its endpoint ID is the public half of `key`.
    ///
    /// `preset` configures the relays, and how the addresses of other hosts are found, such as [`Public`].
    ///
    /// # Errors
    ///
    /// Returns an error if the endpoint can't be bound.
    pub async fn host(
        key: SecretKey,
        locket: PublicKey,
        preset: impl Preset,
    ) -> Result<Self, BindError> {
        Self::bind(key.clone(), key, locket, preset).await
    }

    /// Connects a machine that holds the key of the locket.
    ///
    /// Several machines can hold the key: the endpoint ID is a new one, and each connection begins
    /// with a proof that the machine holds `key`.
    ///
    /// # Errors
    ///
    /// Returns an error if the endpoint can't be bound.
    pub async fn locket(key: SecretKey, preset: impl Preset) -> Result<Self, BindError> {
        let locket = key.public();
        Self::bind(SecretKey::generate(), key, locket, preset).await
    }

    /// Returns the log that `host` serves.
    ///
    /// It connects when it is used, and again after 1 s when the connection is lost. Then reading the
    /// contents that [`load`](Log::load) has returned fails.
    #[must_use]
    pub fn log(&self, host: PublicKey) -> impl Log + Clone + use<> {
        Client::new(self.clone(), host)
    }

    /// Opens a stream to `host`.
    ///
    /// # Errors
    ///
    /// Returns an error if the host can't be reached. If the host rejects the stream, reading from
    /// it returns an error or nothing.
    pub async fn stream(&self, host: PublicKey, protocol: Protocol) -> io::Result<Stream> {
        let (to, from) = self.call(host, &Call::Stream(protocol)).await?;
        Ok(tokio::io::join(from, to))
    }

    /// Accepts the connections of other machines until the router is shut down or dropped.
    ///
    /// A machine is accepted if it holds the key of the locket, or if it is a host of the
    /// [`State`]. A host that is removed loses its connection. The hosts wait until
    /// [`follow`](Self::follow) has read the log, and the holders of the key do not.
    ///
    /// Each stream is passed to `stream` with its peer. A [`Protocol::Login`] is one of
    /// [`Author::Locket`], and every other stream is one of an [`Author::Host`].
    ///
    /// The log host has a `log`. It returns the log for a peer, given the author of the peer's
    /// batches. Only a holder of the key can append a configuration.
    pub fn serve<L, G, F>(
        &self,
        log: Option<impl Fn(Author) -> G + Send + Sync + 'static>,
        stream: impl Fn(Author, Protocol, Stream) -> F + Send + Sync + 'static,
    ) -> Router
    where
        L: Log + 'static,
        G: Future<Output = L> + Send + 'static,
        F: Future<Output = ()> + Send + 'static,
    {
        let handler = Handler {
            net: self.clone(),
            log: log.map(|log| Box::new(move |peer| log(peer).boxed()) as _),
            stream: Box::new(move |peer, protocol, bytes| stream(peer, protocol, bytes).boxed()),
        };
        Router::builder(self.endpoint.clone()).accept(wire::ALPN, handler).spawn()
    }

    /// Keeps the state of the hosts equal to `log`, and uses the relays of the public hosts. Does
    /// not return.
    pub async fn follow(&self, log: &impl Log) {
        let page = log.read(&State::keys(), None).await;
        let (mut state, mut after) = (State::default(), page.position);
        state.apply(page, &self.locket);
        let _ = self.state.set(watch::Sender::new(state));
        let state = self.state.wait().await;
        loop {
            let relays = state.borrow().relays();
            join_all(relays.into_iter().map(|url| self.use_relay(url))).await;
            let page = log.read(&State::keys(), Some(after)).await;
            after = page.position;
            state.send_modify(|state| state.apply(page, &self.locket));
        }
    }

    /// Returns the state of the hosts, once [`follow`](Self::follow) has read the log.
    pub async fn state(&self) -> watch::Receiver<State> {
        self.state.wait().await.subscribe()
    }

    /// Returns the hosts that are connected to the log of this host, or were in the last 60 s, and
    /// the number of their connections.
    #[must_use]
    pub fn hosts(&self) -> watch::Receiver<BTreeMap<HostName, usize>> {
        self.hosts.subscribe()
    }

    /// Waits until another machine of the locket or a public relay answers this machine.
    ///
    /// The answer arrives after the call: a connection that is broken remains open for up to 35 s.
    /// The relay of a public host does not count, as the host itself reaches it without a network.
    /// It takes up to 6 s with a connection to another machine, and longer with a relay only.
    pub async fn online(&self) {
        tokio::select! {
            () = self.peer_answers() => {}
            () = self.relay_answers() => {}
        }
    }

    /// Waits until a machine acknowledges a packet, of which iroh sends one every 5 s, or connects.
    async fn peer_answers(&self) {
        let before = self.acknowledgements();
        loop {
            sleep(Duration::from_secs(1)).await;
            let now = self.acknowledgements();
            if now.iter().any(|(id, count)| before.get(id).is_none_or(|before| count > before)) {
                return;
            }
        }
    }

    /// Returns the number of acknowledgements that each open connection has received.
    fn acknowledgements(&self) -> BTreeMap<usize, u64> {
        let mut connections = self.connections.lock().unwrap_or_else(PoisonError::into_inner);
        let mut received = BTreeMap::new();
        connections.retain(|connection| {
            let open = connection.upgrade().filter(|it| it.close_reason().is_none());
            open.is_some_and(|connection| {
                let frames = connection.stats().frame_rx;
                received.insert(connection.stable_id(), frames.acks + frames.path_acks);
                true
            })
        });
        received
    }

    /// Waits until a public relay accepts a connection, if no machine has answered before.
    async fn relay_answers(&self) {
        let limit = Duration::from_secs(10);
        loop {
            sleep(limit).await;
            let report = self.endpoint.net_report().get();
            let relays = report.iter().flat_map(|report| report.relay_latency.iter());
            // The relays of the locket have no TLS.
            let relays = relays.filter(|(_, url, _)| url.scheme() == "https");
            for url in relays.map(|(_, url, _)| url.clone()).collect::<BTreeSet<_>>() {
                let address = url.host_str().zip(url.port_or_known_default());
                let Some(address) = address else { continue };
                if let Ok(Ok(_)) = timeout(limit, TcpStream::connect(address)).await {
                    return;
                }
            }
        }
    }

    async fn bind(
        id: SecretKey,
        key: SecretKey,
        locket: PublicKey,
        preset: impl Preset,
    ) -> Result<Self, BindError> {
        let streams = QuicTransportConfig::builder().max_concurrent_bidi_streams(STREAMS.into());
        let endpoint = Endpoint::builder(preset).secret_key(id).transport_config(streams.build());
        Ok(Self {
            endpoint: endpoint.bind().await?,
            key,
            locket,
            connections: Arc::default(),
            opened: Arc::default(),
            state: Arc::default(),
            hosts: watch::Sender::default(),
        })
    }

    /// Returns the iroh endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Opens a stream with a call, on a new connection if there is none.
    async fn call(&self, host: PublicKey, call: &Call) -> io::Result<(SendStream, RecvStream)> {
        let opened = Arc::clone(self.opened.lock().await.entry(host).or_default());
        let mut opened = opened.lock().await;
        let connection = match opened.take().filter(|it| it.close_reason().is_none()) {
            Some(connection) => connection,
            None => self.connect(host).await?,
        };
        let connection = opened.insert(connection).clone();
        drop(opened);
        let (mut to, from) = connection.open_bi().await?;
        wire::send(&mut to, call).await?;
        Ok((to, from))
    }

    /// Connects to `host` within 30 s.
    ///
    /// An attempt of iroh looks for the addresses of the host only at its start. Those of the host and
    /// those of this machine can change after it, so other attempts begin beside it. The first
    /// connection ends all of them.
    async fn connect(&self, host: PublicKey) -> io::Result<Connection> {
        let attempt = async || {
            self.use_relay_of(host).await;
            self.endpoint.connect(host, wire::ALPN).await.map_err(io::Error::other)
        };
        let mut attempts = FuturesUnordered::from_iter([attempt()]);
        let mut addresses = self.endpoint.watch_addr();
        let connection = timeout(Duration::from_secs(30), async {
            loop {
                let next = async {
                    sleep(Duration::from_secs(3)).await;
                    let _ = timeout(Duration::from_secs(7), addresses.updated()).await;
                };
                tokio::select! {
                    Some(ended) = attempts.next() => {
                        if ended.is_ok() || attempts.is_empty() {
                            return ended;
                        }
                    }
                    () = next => attempts.push(attempt()),
                }
            }
        });
        let connection = connection.await??;
        let proof = self.key.sign(&wire::proof(&connection)?);
        connection.open_uni().await?.write_all(&proof.to_bytes()).await?;
        self.note(&connection);
        Ok(connection)
    }

    /// Uses a relay of the locket, beside those with which this machine was connected.
    async fn use_relay(&self, url: RelayUrl) {
        let relay = RelayConfig::new(url.clone(), None).with_auth_token(relay_token(&self.locket));
        self.endpoint.insert_relay(url, Arc::new(relay)).await;
    }

    /// Uses the relay that `host` prefers, if it is one of the locket: only those have no TLS.
    async fn use_relay_of(&self, host: PublicKey) {
        let Ok(lookup) = self.endpoint.address_lookup() else { return };
        let mut found = pin!(lookup.resolve(host).filter_map(async |item| item.ok()?.ok()));
        let found = found.next().await;
        let urls = found.iter().flat_map(|item| item.endpoint_info().relay_urls());
        for url in urls.filter(|url| url.scheme() == "http") {
            self.use_relay(url.clone()).await;
        }
    }

    /// Notes a connection to another machine of the locket.
    fn note(&self, connection: &Connection) {
        let mut connections = self.connections.lock().unwrap_or_else(PoisonError::into_inner);
        connections.retain(|connection| connection.upgrade().is_some());
        connections.push(connection.weak_handle());
    }
}

#[cfg(test)]
mod tests {
    use iroh::{
        RelayMode,
        address_lookup::AddressLookup,
        test_utils::{DnsPkarrServer, run_relay_server},
        tls::CaTlsConfig,
    };

    use super::*;

    // r[address.published]
    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_machine_with_a_port_publishes_its_public_addresses() {
        let (relays, relay, _server) = run_relay_server().await.unwrap();
        let dns = DnsPkarrServer::run().await.unwrap();
        let free = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let public = [IpAddr::from([198, 51, 100, 7]), "2001:db8::7".parse().unwrap()];
        let relay = TransportAddr::Relay(relay);
        let with_port = public.map(|ip| TransportAddr::Ip((ip, port).into()));
        for (at, published) in [(None, vec![]), (Some(port), with_port.to_vec())] {
            let builder = Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Custom(relays.clone()))
                .ca_tls_config(CaTlsConfig::insecure_skip_verify())
                .dns_resolver(dns.dns_resolver());
            let publisher = PkarrPublisher::builder(dns.pkarr_url().clone());
            let endpoint = Public { port: at }.publish(builder, publisher).bind().await.unwrap();
            // The last one is at a port to which a router leads only for a while.
            let others = ["192.168.1.7", "10.152.0.9", "100.64.0.7", "fd00::7", "fe80::7"];
            let others = others.map(|ip| (ip.parse::<IpAddr>().unwrap(), port));
            for address in others.into_iter().chain(public.map(|ip| (ip, port))) {
                endpoint.add_external_addr(address.into()).await;
            }
            endpoint.add_external_addr((public[0], port ^ 1).into()).await;
            endpoint.online().await;
            // It publishes each change, one after another.
            sleep(Duration::from_secs(3)).await;
            dns.on_endpoint(&endpoint.id(), Duration::from_secs(10)).await.unwrap();

            let lookup = DnsAddressLookup::builder("dns.iroh.test".into())
                .dns_resolver(dns.dns_resolver())
                .build();
            let mut found = lookup.resolve(endpoint.id()).unwrap();
            let found = found.next().await.unwrap().unwrap().to_endpoint_addr().addrs;
            assert_eq!(found, published.into_iter().chain([relay.clone()]).collect());
        }
    }
}
