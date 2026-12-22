//! `wasi:sockets`: its connection, and the network that serves it.
//!
//! An instance whose component is connected for `wasi:sockets/types` may open any TCP socket, and
//! one connected for `wasi:sockets/ip-name-lookup` may resolve any name; every other instance is
//! refused. UDP is refused to every instance. On a host, wasmtime-wasi serves the interfaces over
//! the host's network, checking each use against the instance's WASI context, which the kernel
//! builds from the connections.
//!
//! An embedder that is not a host, such as a simulation, gives the kernel its own [`Network`]
//! ([`Builder::network`](crate::Builder::network)): what a network does for `edge`. It listens and
//! accepts, connects and resolves names, and each of its connections is a stream of bytes in each
//! direction. The kernel serves `wasi:sockets` over it to each instance connected for it. A socket
//! binds when it listens or connects. A connected socket's `receive` and `send` each take one
//! direction of its connection; dropping the sent stream shuts down the connection's sending side,
//! which the peer reads as its end.

use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use bytes::BytesMut;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use schema::Interface;
use schema::connection::Connections;
use schema::interface::sockets::{IP_NAME_LOOKUP, TYPES};
use schema::native::KERNEL;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;
use wasmtime::component::{
    Access, Accessor, Destination, FutureReader, HasData, Linker, Resource, ResourceTable, Source,
    StreamConsumer, StreamProducer, StreamReader, StreamResult,
};
use wasmtime::{StoreContextMut, bail};
use wasmtime_wasi::p3::bindings::sockets as wasi;
use wasmtime_wasi::sockets::{WasiSockets, WasiSocketsView as _};

use crate::state::State;

/// What a network does for an instance connected for `wasi:sockets`: listens on an address and
/// accepts its connections, connects to an address, and resolves a name.
pub trait Network: Send + Sync + 'static {
    /// Listens on `address`, or, for port 0, on a port the network chooses.
    ///
    /// # Errors
    ///
    /// Returns the network's error, such as [`io::ErrorKind::AddrInUse`] for a port another
    /// socket holds or [`io::ErrorKind::AddrNotAvailable`] for an address the network does not
    /// have.
    fn listen(&self, address: SocketAddr) -> io::Result<Listener>;

    /// Connects to `address`.
    ///
    /// # Errors
    ///
    /// Returns the network's error, such as [`io::ErrorKind::ConnectionRefused`] if nothing
    /// listens there.
    fn connect(&self, address: SocketAddr) -> BoxFuture<'static, io::Result<Connection>>;

    /// Returns the addresses `name`, a DNS name, resolves to.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::NotFound`] if the name resolves to nothing, and any other error if
    /// the resolver fails.
    fn resolve(&self, name: &str) -> BoxFuture<'static, io::Result<Vec<IpAddr>>>;
}

/// A socket listening on one address, and the connections it accepts.
pub struct Listener {
    /// The address it listens on, with the port the network chose if it was asked for port 0.
    pub local: SocketAddr,
    /// Each connection it accepts. A failed accept is the client's, and the listener goes on.
    pub accepted: BoxStream<'static, io::Result<Connection>>,
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listener")
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

/// A connection, accepted or connected: its two addresses, and a stream of bytes each way.
pub struct Connection {
    /// The address of this end.
    pub local: SocketAddr,
    /// The address of the peer.
    pub peer: SocketAddr,
    /// The bytes received, which end when the peer shuts down its sending side.
    pub received: Box<dyn AsyncRead + Send + Unpin>,
    /// The bytes sent. Shutting it down ends what the peer receives.
    pub sent: Box<dyn AsyncWrite + Send + Unpin>,
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("local", &self.local)
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

/// Defines `wasi:sockets` in `linker` for an instance of a component with `connections`: each
/// interface it is connected for over `network`, if the kernel was given one, and otherwise through
/// wasmtime-wasi, over the host's network. An interface it is not connected for is
/// wasmtime-wasi's, whose every use the instance's WASI context refuses.
///
/// # Errors
///
/// Returns wasmtime's error if an interface cannot be defined.
pub(crate) fn add_to_linker(
    linker: &mut Linker<State>,
    network: Option<&Arc<dyn Network>>,
    connections: &Connections,
) -> wasmtime::Result<()> {
    let ours = |interface: &Interface| network.is_some() && connected(connections, interface);
    if ours(&TYPES) {
        types::add_to_linker::<State, Sockets>(linker, State::network)?;
    } else {
        wasi::types::add_to_linker::<State, WasiSockets>(linker, State::sockets)?;
    }
    if ours(&IP_NAME_LOOKUP) {
        ip_name_lookup::add_to_linker::<State, Sockets>(linker, State::network)
    } else {
        wasi::ip_name_lookup::add_to_linker::<State, WasiSockets>(linker, State::sockets)
    }
}

/// Returns whether `connections` admit the calls of `interface`, one of the two of `wasi:sockets`,
/// whose calls take no name.
pub(crate) fn connected(connections: &Connections, interface: &Interface) -> bool {
    connections.admits(interface, &KERNEL, None).is_ok()
}

#[expect(
    dead_code,
    reason = "bindgen generates every item of the WIT, and the kernel uses some"
)]
mod generated {
    wasmtime::component::bindgen!({
        path: ["../locket/wit"],
        inline: "
            package local:sockets;

            world sockets {
                import wasi:sockets/types@0.3.2;
                import wasi:sockets/ip-name-lookup@0.3.2;
            }
        ",
        imports: {
            "wasi:sockets/types.[method]tcp-socket.listen": store | trappable,
            "wasi:sockets/types.[method]tcp-socket.send": store | trappable,
            "wasi:sockets/types.[method]tcp-socket.receive": store | trappable,
            default: trappable,
        },
        with: {
            "wasi:sockets/types.tcp-socket": super::Tcp,
            "wasi:sockets/types.udp-socket": super::Udp,
        },
        additional_derives: [PartialEq, Eq],
    });
}

use generated::wasi::sockets::ip_name_lookup::{self, ErrorCode as LookupError};
use generated::wasi::sockets::types::{
    self, Duration, ErrorCode, IpAddress, IpAddressFamily, IpSocketAddress, Ipv4SocketAddress,
    Ipv6SocketAddress,
};

/// The most bytes one read of a connection takes.
const CAPACITY: usize = 64 * 1024;

/// The host functions of `wasi:sockets` over the kernel's [`Network`].
struct Sockets;

/// What the host functions reach of an instance's store: its resources, and the kernel's
/// network.
pub(crate) struct View<'a> {
    pub(crate) table: &'a mut ResourceTable,
    pub(crate) network: &'a Arc<dyn Network>,
}

impl HasData for Sockets {
    type Data<'a> = View<'a>;
}

/// A TCP socket.
#[expect(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
pub struct Tcp {
    family: IpAddressFamily,
    phase: Phase,
    keep_alive: bool,
}

/// UDP, which no socket has.
#[expect(
    unreachable_pub,
    reason = "bindgen re-exports the resource types it is given"
)]
pub enum Udp {}

/// Where a TCP socket is in its life.
enum Phase {
    /// Created, and not bound.
    Unbound,
    /// Bound to an address, on which it listens once it listens.
    Bound(SocketAddr),
    /// Connecting.
    Connecting,
    /// Connected, with each direction until `receive` or `send` takes it.
    Connected {
        local: SocketAddr,
        peer: SocketAddr,
        received: Option<Box<dyn AsyncRead + Send + Unpin>>,
        sent: Option<Box<dyn AsyncWrite + Send + Unpin>>,
    },
    /// Listening on an address.
    Listening(SocketAddr),
    /// Closed by a failed connect.
    Closed,
}

impl Phase {
    /// Returns the phase of a socket connected through `connection`.
    fn connected(connection: Connection) -> Phase {
        Phase::Connected {
            local: connection.local,
            peer: connection.peer,
            received: Some(connection.received),
            sent: Some(connection.sent),
        }
    }
}

/// A socket function's answer.
type Answer<T> = wasmtime::Result<Result<T, ErrorCode>>;

impl types::Host for View<'_> {}

impl types::HostTcpSocket for View<'_> {
    fn create(&mut self, family: IpAddressFamily) -> Answer<Resource<Tcp>> {
        let tcp = Tcp {
            family,
            phase: Phase::Unbound,
            keep_alive: false,
        };
        Ok(Ok(self.table.push(tcp)?))
    }

    fn bind(&mut self, socket: Resource<Tcp>, address: IpSocketAddress) -> Answer<()> {
        let address = socket_addr(address);
        let tcp = self.table.get_mut(&socket)?;
        if family(&address) != tcp.family {
            return Ok(Err(ErrorCode::InvalidArgument));
        }
        if !matches!(tcp.phase, Phase::Unbound) {
            return Ok(Err(ErrorCode::InvalidState));
        }
        tcp.phase = Phase::Bound(address);
        Ok(Ok(()))
    }

    fn get_local_address(&mut self, socket: Resource<Tcp>) -> Answer<IpSocketAddress> {
        Ok(match self.table.get(&socket)?.phase {
            Phase::Bound(local) | Phase::Listening(local) | Phase::Connected { local, .. } => {
                Ok(ip_socket_address(local))
            }
            _ => Err(ErrorCode::InvalidState),
        })
    }

    fn get_remote_address(&mut self, socket: Resource<Tcp>) -> Answer<IpSocketAddress> {
        Ok(match self.table.get(&socket)?.phase {
            Phase::Connected { peer, .. } => Ok(ip_socket_address(peer)),
            _ => Err(ErrorCode::InvalidState),
        })
    }

    fn get_is_listening(&mut self, socket: Resource<Tcp>) -> wasmtime::Result<bool> {
        Ok(matches!(
            self.table.get(&socket)?.phase,
            Phase::Listening(_)
        ))
    }

    fn get_address_family(&mut self, socket: Resource<Tcp>) -> wasmtime::Result<IpAddressFamily> {
        Ok(self.table.get(&socket)?.family)
    }

    fn set_listen_backlog_size(&mut self, socket: Resource<Tcp>, value: u64) -> Answer<()> {
        self.table.get(&socket)?;
        Ok(if value == 0 {
            Err(ErrorCode::InvalidArgument)
        } else {
            Ok(())
        })
    }

    fn get_keep_alive_enabled(&mut self, socket: Resource<Tcp>) -> Answer<bool> {
        Ok(Ok(self.table.get(&socket)?.keep_alive))
    }

    fn set_keep_alive_enabled(&mut self, socket: Resource<Tcp>, value: bool) -> Answer<()> {
        self.table.get_mut(&socket)?.keep_alive = value;
        Ok(Ok(()))
    }

    fn get_keep_alive_idle_time(&mut self, _: Resource<Tcp>) -> Answer<Duration> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn set_keep_alive_idle_time(&mut self, _: Resource<Tcp>, _: Duration) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_keep_alive_interval(&mut self, _: Resource<Tcp>) -> Answer<Duration> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn set_keep_alive_interval(&mut self, _: Resource<Tcp>, _: Duration) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_keep_alive_count(&mut self, _: Resource<Tcp>) -> Answer<u32> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn set_keep_alive_count(&mut self, _: Resource<Tcp>, _: u32) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_hop_limit(&mut self, _: Resource<Tcp>) -> Answer<u8> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn set_hop_limit(&mut self, _: Resource<Tcp>, _: u8) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_receive_buffer_size(&mut self, _: Resource<Tcp>) -> Answer<u64> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn set_receive_buffer_size(&mut self, _: Resource<Tcp>, _: u64) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_send_buffer_size(&mut self, _: Resource<Tcp>) -> Answer<u64> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn set_send_buffer_size(&mut self, _: Resource<Tcp>, _: u64) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn drop(&mut self, socket: Resource<Tcp>) -> wasmtime::Result<()> {
        self.table.delete(socket)?;
        Ok(())
    }
}

impl<T: Send> types::HostTcpSocketWithStore<T> for Sockets {
    async fn connect(
        store: &Accessor<T, Self>,
        socket: Resource<Tcp>,
        remote: IpSocketAddress,
    ) -> Answer<()> {
        let remote = socket_addr(remote);
        let started = store.with(|mut access| -> Answer<Arc<dyn Network>> {
            let view = access.get();
            let network = Arc::clone(view.network);
            let tcp = view.table.get_mut(&socket)?;
            if family(&remote) != tcp.family || remote.ip().is_unspecified() || remote.port() == 0 {
                return Ok(Err(ErrorCode::InvalidArgument));
            }
            if !matches!(tcp.phase, Phase::Unbound | Phase::Bound(_)) {
                return Ok(Err(ErrorCode::InvalidState));
            }
            tcp.phase = Phase::Connecting;
            Ok(Ok(network))
        })?;
        let network = match started {
            Ok(network) => network,
            Err(code) => return Ok(Err(code)),
        };
        let connected = network.connect(remote).await;
        store.with(|mut access| {
            let tcp = access.get().table.get_mut(&socket)?;
            Ok(match connected {
                Ok(connection) => {
                    tcp.phase = Phase::connected(connection);
                    Ok(())
                }
                Err(error) => {
                    tcp.phase = Phase::Closed;
                    Err(code(&error))
                }
            })
        })
    }

    fn listen(
        mut store: Access<'_, T, Self>,
        socket: Resource<Tcp>,
    ) -> Answer<StreamReader<Resource<Tcp>>> {
        let getter = store.getter();
        let listened = {
            let view = store.get();
            let network = Arc::clone(view.network);
            let tcp = view.table.get_mut(&socket)?;
            let address = match tcp.phase {
                Phase::Bound(address) => Ok(address),
                Phase::Unbound => Ok(unspecified(tcp.family)),
                _ => Err(ErrorCode::InvalidState),
            };
            let listened =
                address.and_then(|address| network.listen(address).map_err(|e| code(&e)));
            if let Ok(listener) = &listened {
                tcp.phase = Phase::Listening(listener.local);
            }
            listened.map(|listener| (listener, tcp.family))
        };
        let (listener, family) = match listened {
            Ok(listened) => listened,
            Err(code) => return Ok(Err(code)),
        };
        let accepting = Accepting {
            accepted: listener.accepted,
            family,
            getter,
        };
        Ok(Ok(StreamReader::new(&mut store, accepting)?))
    }

    fn send(
        mut store: Access<'_, T, Self>,
        socket: Resource<Tcp>,
        mut data: StreamReader<u8>,
    ) -> wasmtime::Result<FutureReader<Result<(), ErrorCode>>> {
        let sent = match &mut store.get().table.get_mut(&socket)?.phase {
            Phase::Connected { sent, .. } => sent.take().ok_or(ErrorCode::InvalidState),
            _ => Err(ErrorCode::InvalidState),
        };
        let writer = match sent {
            Ok(writer) => writer,
            Err(code) => {
                data.close(&mut store)?;
                return FutureReader::new(&mut store, async move {
                    Ok::<_, wasmtime::Error>(Err(code))
                });
            }
        };
        let (end, ended) = oneshot::channel();
        let sending = Sending {
            writer,
            flushing: false,
            failed: None,
            end: Some(end),
        };
        data.pipe(&mut store, sending)?;
        FutureReader::new(&mut store, async move {
            Ok::<_, wasmtime::Error>(ended.await.unwrap_or(Ok(())))
        })
    }

    fn receive(
        mut store: Access<'_, T, Self>,
        socket: Resource<Tcp>,
    ) -> wasmtime::Result<(StreamReader<u8>, FutureReader<Result<(), ErrorCode>>)> {
        let received = match &mut store.get().table.get_mut(&socket)?.phase {
            Phase::Connected { received, .. } => received.take().ok_or(ErrorCode::InvalidState),
            _ => Err(ErrorCode::InvalidState),
        };
        let reader =
            match received {
                Ok(reader) => reader,
                Err(code) => {
                    let stream = StreamReader::new(&mut store, std::iter::empty())?;
                    let end = FutureReader::new(&mut store, async move {
                        Ok::<_, wasmtime::Error>(Err(code))
                    })?;
                    return Ok((stream, end));
                }
            };
        let (end, ended) = oneshot::channel();
        let receiving = Receiving {
            reader,
            end: Some(end),
        };
        let stream = StreamReader::new(&mut store, receiving)?;
        let end = FutureReader::new(&mut store, async move {
            Ok::<_, wasmtime::Error>(ended.await.unwrap_or(Ok(())))
        })?;
        Ok((stream, end))
    }
}

impl types::HostUdpSocket for View<'_> {
    fn create(&mut self, _: IpAddressFamily) -> Answer<Resource<Udp>> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn bind(&mut self, _: Resource<Udp>, _: IpSocketAddress) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn connect(&mut self, _: Resource<Udp>, _: IpSocketAddress) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn disconnect(&mut self, _: Resource<Udp>) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_local_address(&mut self, _: Resource<Udp>) -> Answer<IpSocketAddress> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_remote_address(&mut self, _: Resource<Udp>) -> Answer<IpSocketAddress> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_address_family(&mut self, _: Resource<Udp>) -> wasmtime::Result<IpAddressFamily> {
        bail!("no UDP socket exists")
    }

    fn get_unicast_hop_limit(&mut self, _: Resource<Udp>) -> Answer<u8> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn set_unicast_hop_limit(&mut self, _: Resource<Udp>, _: u8) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_receive_buffer_size(&mut self, _: Resource<Udp>) -> Answer<u64> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn set_receive_buffer_size(&mut self, _: Resource<Udp>, _: u64) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn get_send_buffer_size(&mut self, _: Resource<Udp>) -> Answer<u64> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn set_send_buffer_size(&mut self, _: Resource<Udp>, _: u64) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    fn drop(&mut self, _: Resource<Udp>) -> wasmtime::Result<()> {
        bail!("no UDP socket exists")
    }
}

impl<T: Send> types::HostUdpSocketWithStore<T> for Sockets {
    async fn send(
        _: &Accessor<T, Self>,
        _: Resource<Udp>,
        _: Vec<u8>,
        _: Option<IpSocketAddress>,
    ) -> Answer<()> {
        Ok(Err(ErrorCode::NotSupported))
    }

    async fn receive(
        _: &Accessor<T, Self>,
        _: Resource<Udp>,
    ) -> Answer<(Vec<u8>, IpSocketAddress)> {
        Ok(Err(ErrorCode::NotSupported))
    }
}

impl ip_name_lookup::Host for View<'_> {}

impl<T: Send> ip_name_lookup::HostWithStore<T> for Sockets {
    async fn resolve_addresses(
        store: &Accessor<T, Self>,
        name: String,
    ) -> wasmtime::Result<Result<Vec<IpAddress>, LookupError>> {
        let bare = name.trim_start_matches('[').trim_end_matches(']');
        if let Ok(address) = bare.parse::<IpAddr>() {
            return Ok(Ok(vec![ip_address(address.to_canonical())]));
        }
        if name.is_empty() {
            return Ok(Err(LookupError::InvalidArgument));
        }
        let network = store.with(|mut access| Arc::clone(access.get().network));
        Ok(match network.resolve(&name).await {
            Ok(addresses) if !addresses.is_empty() => Ok(addresses
                .into_iter()
                .map(|address| ip_address(address.to_canonical()))
                .collect()),
            Ok(_) => Err(LookupError::NameUnresolvable),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Err(LookupError::NameUnresolvable)
            }
            Err(_) => Err(LookupError::TemporaryResolverFailure),
        })
    }
}

/// The stream of a listening socket's accepted connections, each a connected socket.
struct Accepting<F> {
    accepted: BoxStream<'static, io::Result<Connection>>,
    family: IpAddressFamily,
    getter: F,
}

impl<D, F> StreamProducer<D> for Accepting<F>
where
    D: 'static,
    F: FnMut(&mut D) -> View<'_> + Send + Unpin + 'static,
{
    type Item = Resource<Tcp>;
    type Buffer = Option<Resource<Tcp>>;

    fn poll_produce<'a>(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let this = self.get_mut();
        loop {
            match this.accepted.poll_next_unpin(cx) {
                // A failed accept is the client's, and the listener goes on.
                Poll::Ready(Some(Err(_))) => {}
                Poll::Ready(Some(Ok(connection))) => {
                    let tcp = Tcp {
                        family: this.family,
                        phase: Phase::connected(connection),
                        keep_alive: false,
                    };
                    let socket = (this.getter)(store.data_mut()).table.push(tcp)?;
                    destination.set_buffer(Some(socket));
                    return Poll::Ready(Ok(StreamResult::Completed));
                }
                Poll::Ready(None) => return Poll::Ready(Ok(StreamResult::Dropped)),
                Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// The bytes a connection receives, and its end once they end.
struct Receiving {
    reader: Box<dyn AsyncRead + Send + Unpin>,
    end: Option<oneshot::Sender<Result<(), ErrorCode>>>,
}

impl Receiving {
    /// Sends how the received bytes ended, once.
    fn end(&mut self, ended: Result<(), ErrorCode>) {
        if let Some(end) = self.end.take() {
            drop(end.send(ended));
        }
    }
}

impl Drop for Receiving {
    fn drop(&mut self) {
        self.end(Ok(()));
    }
}

impl<D> StreamProducer<D> for Receiving {
    type Item = u8;
    type Buffer = BytesMut;

    fn poll_produce<'a>(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _: StoreContextMut<'a, D>,
        mut destination: Destination<'a, u8, BytesMut>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let this = self.get_mut();
        let mut read = BytesMut::with_capacity(CAPACITY);
        match tokio_util::io::poll_read_buf(Pin::new(&mut this.reader), cx, &mut read) {
            Poll::Ready(Ok(0)) => {
                this.end(Ok(()));
                Poll::Ready(Ok(StreamResult::Dropped))
            }
            Poll::Ready(Ok(_)) => {
                destination.set_buffer(read);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(error)) => {
                this.end(Err(code(&error)));
                Poll::Ready(Ok(StreamResult::Dropped))
            }
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The bytes a connection sends. Once the stream ends the connection's sending side is shut
/// down, and the end is sent: `ok`, or the error that stopped the bytes.
struct Sending {
    writer: Box<dyn AsyncWrite + Send + Unpin>,
    flushing: bool,
    failed: Option<ErrorCode>,
    end: Option<oneshot::Sender<Result<(), ErrorCode>>>,
}

impl Drop for Sending {
    fn drop(&mut self) {
        // A connection of the network shuts down its sending side at once, so one poll does it.
        let mut cx = Context::from_waker(Waker::noop());
        drop(Pin::new(&mut self.writer).poll_shutdown(&mut cx));
        if let Some(end) = self.end.take() {
            drop(end.send(self.failed.take().map_or(Ok(()), Err)));
        }
    }
}

impl Sending {
    /// Records `failed` as why the bytes stopped, and drops the stream.
    fn fail(&mut self, failed: ErrorCode) -> Poll<wasmtime::Result<StreamResult>> {
        self.failed = Some(failed);
        Poll::Ready(Ok(StreamResult::Dropped))
    }

    /// Flushes the bytes written.
    fn poll_flush(
        &mut self,
        cx: &mut Context<'_>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        match Pin::new(&mut self.writer).poll_flush(cx) {
            Poll::Ready(Ok(())) => {
                self.flushing = false;
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(error)) => self.fail(code(&error)),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => {
                self.flushing = true;
                Poll::Pending
            }
        }
    }
}

impl<D> StreamConsumer<D> for Sending {
    type Item = u8;

    fn poll_consume(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        store: StoreContextMut<'_, D>,
        source: Source<'_, u8>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let this = self.get_mut();
        if this.flushing {
            return this.poll_flush(cx, finish);
        }
        let mut source = source.as_direct(store);
        let bytes = source.remaining()?;
        if bytes.is_empty() {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        match Pin::new(&mut this.writer).poll_write(cx, bytes) {
            Poll::Ready(Ok(0)) => this.fail(ErrorCode::ConnectionBroken),
            Poll::Ready(Ok(written)) => {
                source.mark_read(written);
                this.poll_flush(cx, finish)
            }
            Poll::Ready(Err(error)) => this.fail(code(&error)),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Returns the `wasi:sockets` error for `error`.
fn code(error: &io::Error) -> ErrorCode {
    use io::ErrorKind as Kind;

    match error.kind() {
        Kind::ConnectionRefused => ErrorCode::ConnectionRefused,
        Kind::ConnectionReset => ErrorCode::ConnectionReset,
        Kind::ConnectionAborted => ErrorCode::ConnectionAborted,
        Kind::BrokenPipe => ErrorCode::ConnectionBroken,
        Kind::TimedOut => ErrorCode::Timeout,
        Kind::AddrInUse => ErrorCode::AddressInUse,
        Kind::AddrNotAvailable => ErrorCode::AddressNotBindable,
        Kind::PermissionDenied => ErrorCode::AccessDenied,
        Kind::HostUnreachable | Kind::NetworkUnreachable | Kind::NetworkDown => {
            ErrorCode::RemoteUnreachable
        }
        Kind::InvalidInput => ErrorCode::InvalidArgument,
        _ => ErrorCode::Other(Some(error.to_string())),
    }
}

/// Returns the family of `address`.
fn family(address: &SocketAddr) -> IpAddressFamily {
    match address {
        SocketAddr::V4(_) => IpAddressFamily::Ipv4,
        SocketAddr::V6(_) => IpAddressFamily::Ipv6,
    }
}

/// Returns the unspecified address of `family`, at port 0.
fn unspecified(family: IpAddressFamily) -> SocketAddr {
    match family {
        IpAddressFamily::Ipv4 => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        IpAddressFamily::Ipv6 => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
    }
}

/// Converts `address` from `wasi:sockets`.
fn socket_addr(address: IpSocketAddress) -> SocketAddr {
    match address {
        IpSocketAddress::Ipv4(address) => {
            let (a, b, c, d) = address.address;
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), address.port))
        }
        IpSocketAddress::Ipv6(address) => {
            let (a, b, c, d, e, f, g, h) = address.address;
            let ip = Ipv6Addr::new(a, b, c, d, e, f, g, h);
            let v6 = SocketAddrV6::new(ip, address.port, address.flow_info, address.scope_id);
            SocketAddr::V6(v6)
        }
    }
}

/// Converts `address` to `wasi:sockets`.
fn ip_socket_address(address: SocketAddr) -> IpSocketAddress {
    match address {
        SocketAddr::V4(address) => {
            let [a, b, c, d] = address.ip().octets();
            IpSocketAddress::Ipv4(Ipv4SocketAddress {
                port: address.port(),
                address: (a, b, c, d),
            })
        }
        SocketAddr::V6(address) => {
            let [a, b, c, d, e, f, g, h] = address.ip().segments();
            IpSocketAddress::Ipv6(Ipv6SocketAddress {
                port: address.port(),
                flow_info: address.flowinfo(),
                address: (a, b, c, d, e, f, g, h),
                scope_id: address.scope_id(),
            })
        }
    }
}

/// Converts `address` to `wasi:sockets`.
fn ip_address(address: IpAddr) -> IpAddress {
    match address {
        IpAddr::V4(address) => {
            let [a, b, c, d] = address.octets();
            IpAddress::Ipv4((a, b, c, d))
        }
        IpAddr::V6(address) => {
            let [a, b, c, d, e, f, g, h] = address.segments();
            IpAddress::Ipv6((a, b, c, d, e, f, g, h))
        }
    }
}
