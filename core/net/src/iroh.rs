//! The hosts joined by iroh: a stream of QUIC for each call, over one connection to each host.

use std::collections::BTreeSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::future::{BoxFuture, Shared};
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use identity::{EndpointId, RelayUrl, SecretKey};
use iroh::address_lookup::{self, AddressLookup, EndpointInfo, Item};
use iroh::endpoint::{
    Closed, Connection, ConnectionError, QuicTransportConfig, RecvStream, SendStream, VarInt,
    default_relay_mode, presets,
};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{EndpointAddr, RelayConfig, RelayMap, RelayMode, TransportAddr, Watcher as _};
use iroh_util::connection_pool::{ConnectionPool, ConnectionRef, Options};
use schema::wire::ALPN;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Mutex, watch};
use tokio::task::JoinSet;
use tokio_util::task::AbortOnDropHandle;

use crate::call::{Duplex, Incoming};
use crate::endpoint::{Service, Transport};
use crate::{Error, Result};

/// The code with which a host closes the connection of one that it does not admit.
const REFUSED: VarInt = VarInt::from_u32(1);

/// The calls that another host may have open at once, most of which wait for something to change.
/// One more waits until another ends.
const CALLS: VarInt = VarInt::from_u32(1024);

/// The time in which a host is reached, by a relay if need be.
const CONNECT: Duration = Duration::from_secs(30);

pub(crate) async fn bind(key: SecretKey, port: Option<u16>) -> Result<iroh::Endpoint> {
    let transport = QuicTransportConfig::builder().max_concurrent_bidi_streams(CALLS);
    let relays = default_relay_mode().relay_map();
    let builder = iroh::Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .transport_config(transport.build())
        .address_lookup(OwnRelays(relays.clone()))
        .relay_mode(RelayMode::Custom(relays));
    let builder = match port {
        Some(port) => builder
            .bind_addr(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))
            .map_err(|error| Error::Bind(error.into()))?,
        None => builder,
    };
    (builder.bind().await).map_err(|error| Error::Bind(error.into()))
}

/// Finds each host by the relays of this endpoint, which share the map: a host has one of them as its
/// home relay, and iroh asks them all. So no host publishes where it is.
#[derive(Debug)]
struct OwnRelays(RelayMap);

impl AddressLookup for OwnRelays {
    fn resolve(
        &self,
        host: EndpointId,
    ) -> Option<BoxStream<'static, Result<Item, address_lookup::Error>>> {
        let relays: Vec<_> = self.0.urls();
        let relays = relays.into_iter().map(TransportAddr::Relay);
        let address = EndpointAddr::from_parts(host, relays);
        let found = Item::new(EndpointInfo::from(address), "relays", None);
        Some(stream::iter([Ok(found)]).boxed())
    }
}

pub(crate) struct Iroh {
    endpoint: iroh::Endpoint,
    pool: ConnectionPool,
    router: OnceLock<Router>,
    /// The relay in use beside iroh's.
    relay: Mutex<Option<RelayUrl>>,
    addresses: watch::Receiver<BTreeSet<IpAddr>>,
    _watched: AbortOnDropHandle<()>,
}

impl Iroh {
    pub(crate) fn new(endpoint: iroh::Endpoint) -> Iroh {
        let mut options = Options::default();
        options.connect_timeout = CONNECT;
        let mut watcher = endpoint.watch_addr();
        let (watched, addresses) = watch::channel(reached(&watcher.get()));
        let watched = tokio::spawn(async move {
            let mut changes = watcher.stream_updates_only();
            while let Some(address) = changes.next().await {
                watched.send_if_modified(|addresses| {
                    let reached = reached(&address);
                    let changed = *addresses != reached;
                    *addresses = reached;
                    changed
                });
            }
        });
        Iroh {
            pool: ConnectionPool::new(endpoint.clone(), ALPN, options),
            endpoint,
            router: OnceLock::new(),
            relay: Mutex::default(),
            addresses,
            _watched: AbortOnDropHandle::new(watched),
        }
    }
}

/// Returns the addresses of `endpoint` at which another host reaches it.
fn reached(endpoint: &EndpointAddr) -> BTreeSet<IpAddr> {
    let addresses = endpoint.ip_addrs().map(|address| address.ip());
    addresses.filter(|ip| !ip.is_loopback()).collect()
}

impl Transport for Iroh {
    fn open(&self, to: EndpointId) -> BoxFuture<'_, Result<Box<dyn Duplex>>> {
        async move {
            let connection = self.pool.get_or_connect(to).await;
            let connection = connection.map_err(|error| Error::Unreached(error.into()))?;
            let closed = connection.weak_handle().closed().boxed().shared();
            let (to, from) =
                (connection.open_bi().await).map_err(|error| match refused(&closed) {
                    true => Error::Refused,
                    false => Error::Unreached(error.into()),
                })?;
            let stream = Stream {
                to,
                from,
                closed,
                _connection: connection,
            };
            Ok(Box::new(stream) as Box<dyn Duplex>)
        }
        .boxed()
    }

    fn serve(&self, service: Arc<dyn Service>) {
        self.router.get_or_init(|| {
            let router = Router::builder(self.endpoint.clone());
            router.accept(ALPN, Protocol(service)).spawn()
        });
    }

    fn relay(&self, relay: Option<RelayUrl>) -> BoxFuture<'_, ()> {
        async move {
            let mut used = self.relay.lock().await;
            if *used == relay {
                return;
            }
            if let Some(relay) = &relay {
                let config = Arc::new(RelayConfig::from(relay.clone()));
                self.endpoint.insert_relay(relay.clone(), config).await;
            }
            if let Some(before) = std::mem::replace(&mut *used, relay) {
                self.endpoint.remove_relay(&before).await;
            }
        }
        .boxed()
    }

    fn addresses(&self) -> watch::Receiver<BTreeSet<IpAddr>> {
        self.addresses.clone()
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        async move {
            if let Some(router) = self.router.get()
                && let Err(error) = router.shutdown().await
            {
                tracing::warn!("the endpoint failed as it closed: {error}");
            }
            self.endpoint.close().await;
        }
        .boxed()
    }
}

struct Protocol(Arc<dyn Service>);

impl std::fmt::Debug for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Protocol")
    }
}

impl ProtocolHandler for Protocol {
    /// Answers the calls of one connection until it closes, which drops those still open.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let peer = connection.remote_id();
        let mut calls = JoinSet::new();
        while let Ok((to, from)) = connection.accept_bi().await {
            if !self.0.admits(peer) {
                connection.close(REFUSED, b"not admitted");
                break;
            }
            while calls.try_join_next().is_some() {}
            let gone = to.stopped().map(drop).boxed();
            let stream = Box::new(tokio::io::join(from, to));
            calls.spawn((self.0).answer_on(peer, Incoming { stream, gone }));
        }
        Ok(())
    }
}

/// Resolves once a connection closes, to the first reason: the pool closes one that its peer closed.
type Closing = Shared<BoxFuture<'static, Option<Closed>>>;

/// Returns whether the peer has closed the connection as it does not admit this host.
fn refused(closed: &Closing) -> bool {
    let reason = closed.clone().now_or_never().flatten();
    reason.is_some_and(|closed| {
        matches!(closed.reason, ConnectionError::ApplicationClosed(it) if it.error_code == REFUSED)
    })
}

/// The caller's side of a stream. It holds the connection, which the pool closes once it has been
/// idle for a while.
struct Stream {
    to: SendStream,
    from: RecvStream,
    closed: Closing,
    _connection: ConnectionRef,
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let read = AsyncRead::poll_read(Pin::new(&mut self.from), cx, buffer);
        read.map_err(|error| match refused(&self.closed) {
            true => io::ErrorKind::PermissionDenied.into(),
            false => error,
        })
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.to), cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_flush(Pin::new(&mut self.to), cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_shutdown(Pin::new(&mut self.to), cx)
    }
}

/// The tests are in real time.
#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    use iroh::address_lookup::memory::MemoryLookup;
    use schema::Interface;
    use schema::test::{LAPTOP, LOCKET, SITE, VM, root};
    use schema::wire::{Head, Request, Sender};
    use tokio::sync::Notify;

    use super::*;
    use crate::{Endpoint, Handler, Message};

    /// Answers each call with its own body, but a call of a value with nothing.
    #[derive(Default)]
    struct Echo {
        stranger: AtomicBool,
        answered: AtomicBool,
        /// Notified once a call that nothing answers is dropped.
        dropped: Arc<Notify>,
    }

    impl Handler for Arc<Echo> {
        fn admits(&self, _: EndpointId) -> bool {
            !self.stranger.load(SeqCst)
        }

        async fn answer(
            &self,
            _: EndpointId,
            request: Message<Request>,
        ) -> schema::Result<Message> {
            self.answered.store(true, SeqCst);
            if request.value.values.is_empty() {
                return Ok(request.map(|request| request.values));
            }
            struct Held(Arc<Notify>);
            impl Drop for Held {
                fn drop(&mut self) {
                    self.0.notify_one();
                }
            }
            let _held = Held(Arc::clone(&self.dropped));
            std::future::pending().await
        }
    }

    async fn host(host: &schema::Name, found: &MemoryLookup) -> (EndpointId, Endpoint) {
        let key = root(0).child(&LOCKET).child(host).endpoint_key();
        let builder = iroh::Endpoint::builder(presets::Minimal).secret_key(key);
        let builder = builder.clear_ip_transports().address_lookup(found.clone());
        let builder = builder.bind_addr((Ipv4Addr::LOCALHOST, 0));
        let endpoint = builder.expect("an address").bind().await.expect("bound");
        let port = endpoint.bound_sockets()[0].port();
        let here = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into();
        found.set_endpoint_info(EndpointAddr::new(endpoint.id()).with_ip_addr(here));
        (endpoint.id(), Endpoint::iroh(endpoint))
    }

    fn request(values: &[u8], chunks: Vec<Vec<u8>>) -> Message<Request> {
        Message {
            value: Request {
                head: Head {
                    serial: None,
                    sender: Sender::Component(SITE),
                    target: SITE,
                    interface: Interface::from_static("test:x/x@1.0.0"),
                    function: "f".to_owned(),
                },
                values: values.to_vec(),
            },
            body: stream::iter(chunks.into_iter().map(|chunk| Ok(chunk.into()))).boxed(),
        }
    }

    #[tokio::test]
    async fn a_call_is_carried_once_its_peer_is_admitted_and_is_dropped_with_its_caller() {
        let found = MemoryLookup::new();
        let (_, laptop) = host(&LAPTOP, &found).await;
        let (id, vm) = host(&VM, &found).await;
        let echo = Arc::new(Echo::default());
        vm.serve(Arc::clone(&echo));

        echo.stranger.store(true, SeqCst);
        let refused = laptop.call(id, request(b"", Vec::new())).await;
        assert_matches!(refused, Err(Error::Refused));
        assert!(!echo.answered.load(SeqCst), "a stranger's call is not read");
        echo.stranger.store(false, SeqCst);

        // More than the window of a stream, both of which nobody reads yet.
        let large = vec![vec![7; 1 << 20]; 8];
        let unread = laptop.call(id, request(b"", large.clone())).await;
        let unread = unread.expect("an answer");
        let small = laptop.call(id, request(b"", vec![b"chunk".to_vec()])).await;
        let small: Vec<_> = small.expect("an answer").body.collect().await;
        assert_matches!(&small[..], [Ok(chunk)] if chunk[..] == b"chunk"[..]);
        let read: Vec<_> = unread
            .body
            .map(|chunk| chunk.expect("a chunk"))
            .collect()
            .await;
        assert!(read == large, "the body arrives chunk by chunk");

        let waiting = laptop.call(id, request(b"wait", Vec::new()));
        assert!(
            tokio::time::timeout(Duration::from_millis(200), waiting)
                .await
                .is_err()
        );
        let dropped = tokio::time::timeout(Duration::from_secs(10), echo.dropped.notified());
        dropped.await.expect("the call is dropped with its caller");

        // An open call ends as the connection does once its peer is no longer admitted.
        let open = Message {
            body: stream::pending().boxed(),
            ..request(b"", Vec::new())
        };
        let mut open = laptop.call(id, open).await.expect("an answer");
        echo.stranger.store(true, SeqCst);
        let refused = laptop.call(id, request(b"", Vec::new())).await;
        assert_matches!(refused, Err(Error::Refused));
        assert_matches!(open.body.next().await, Some(Err(schema::Error::Retry(_))));
        laptop.close().await;
        vm.close().await;
    }

    #[tokio::test]
    async fn a_host_that_restarts_ends_its_calls_and_answers_the_next() {
        let found = MemoryLookup::new();
        let (_, laptop) = host(&LAPTOP, &found).await;
        let (id, vm) = host(&VM, &found).await;
        vm.serve(Arc::new(Echo::default()));
        let open = Message {
            body: stream::pending().boxed(),
            ..request(b"", Vec::new())
        };
        let mut open = laptop.call(id, open).await.expect("an answer");
        vm.close().await;
        assert_matches!(open.body.next().await, Some(Err(schema::Error::Retry(_))));
        let (_, vm) = host(&VM, &found).await;
        vm.serve(Arc::new(Echo::default()));
        assert_matches!(laptop.call(id, request(b"", Vec::new())).await, Ok(_));
        laptop.close().await;
        vm.close().await;
    }
}
