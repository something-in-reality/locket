//! `wasi:sockets` over the network in memory ([`Reach`]), for the components of a simulation's
//! kernels that are connected for it.
//!
//! wasmtime-wasi's sockets are the operating system's alone, so [`Reach::link`] defines other
//! functions in their place: those that the locket's components call. A component that calls another
//! function of a TCP socket does not link, and the error names the function.
//!
//! A socket binds when it listens or connects. A connected socket's `receive` and `send` each take
//! one direction of its connection; dropping the sent stream shuts down the connection's sending
//! side, which the peer reads as its end.

use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use bytes::BytesMut;
use schema::Interface;
use schema::interface::sockets::IP_NAME_LOOKUP;
use tokio::io::{AsyncWrite as _, DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::{mpsc, oneshot};
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Destination, FutureReader, Linker, Resource, ResourceType, Source, StreamConsumer,
    StreamProducer, StreamReader, StreamResult,
};
use wasmtime_wasi::WasiView;
use wasmtime_wasi::p3::bindings::sockets::ip_name_lookup::ErrorCode as LookupError;
use wasmtime_wasi::p3::bindings::sockets::types::{
    ErrorCode, IpAddress, IpAddressFamily, IpSocketAddress,
};

use crate::internet::{Connection, Reach};

/// The most bytes one read of a connection takes.
const CAPACITY: usize = 64 * 1024;

/// What a socket function answers, as the linker takes it.
type Answer<T> = wasmtime::Result<(Result<T, ErrorCode>,)>;

/// How a direction of a connection ended, once it has.
type End = FutureReader<Result<(), ErrorCode>>;

impl Reach {
    /// Defines in `linker` the functions of `interface`, one of the two of `wasi:sockets`, that the
    /// locket's components call.
    ///
    /// # Errors
    ///
    /// Returns wasmtime's error if a function cannot be defined.
    pub(crate) fn link<T: WasiView + 'static>(
        &self,
        linker: &mut Linker<T>,
        interface: &Interface,
    ) -> wasmtime::Result<()> {
        let mut linker = linker.instance(interface)?;
        let reach = self.clone();
        if *interface == IP_NAME_LOOKUP {
            return linker.func_wrap_concurrent(
                "resolve-addresses",
                move |_, (name,): (String,)| {
                    let resolved = reach.resolve(&name);
                    Box::pin(async move { Ok((resolved,)) })
                },
            );
        }
        let tcp = ResourceType::host::<Tcp>();
        linker.resource("tcp-socket", tcp, |mut store, socket| {
            let socket = Resource::<Tcp>::new_own(socket);
            store.data_mut().ctx().table.delete(socket)?;
            Ok(())
        })?;
        linker.func_wrap(
            "[static]tcp-socket.create",
            |mut store, (family,): (IpAddressFamily,)| -> Answer<_> {
                let phase = Phase::Unbound;
                let created = store.data_mut().ctx().table.push(Tcp { family, phase })?;
                Ok((Ok(created),))
            },
        )?;
        linker.func_wrap(
            "[method]tcp-socket.bind",
            |mut store, (socket, address): (Resource<Tcp>, IpSocketAddress)| -> Answer<_> {
                Ok((get(store.data_mut(), &socket)?.bind(address.into()),))
            },
        )?;
        let connecting = self.clone();
        linker.func_wrap_concurrent(
            "[method]tcp-socket.connect",
            move |accessor, (socket, address): (Resource<Tcp>, IpSocketAddress)| {
                let connected = accessor.with(|mut store| -> Answer<_> {
                    let socket = get(store.data_mut(), &socket)?;
                    Ok((socket.connect(&connecting, address.into()),))
                });
                Box::pin(async move { connected })
            },
        )?;
        linker.func_wrap(
            "[method]tcp-socket.listen",
            move |mut store, (socket,): (Resource<Tcp>,)| -> Answer<_> {
                Ok((match get(store.data_mut(), &socket)?.listen(&reach) {
                    Ok(accepting) => Ok(StreamReader::new(store, accepting)?),
                    Err(code) => Err(code),
                },))
            },
        )?;
        linker.func_wrap("[method]tcp-socket.send", send)?;
        linker.func_wrap("[method]tcp-socket.receive", receive)?;
        linker.func_wrap(
            "[method]tcp-socket.get-local-address",
            |mut store, (socket,): (Resource<Tcp>,)| -> Answer<IpSocketAddress> {
                Ok((match get(store.data_mut(), &socket)?.phase {
                    Phase::Bound(local)
                    | Phase::Listening(local)
                    | Phase::Connected { local, .. } => Ok(local.into()),
                    Phase::Unbound | Phase::Closed => Err(ErrorCode::InvalidState),
                },))
            },
        )?;
        linker.func_wrap(
            "[method]tcp-socket.get-remote-address",
            |mut store, (socket,): (Resource<Tcp>,)| -> Answer<IpSocketAddress> {
                Ok((match get(store.data_mut(), &socket)?.phase {
                    Phase::Connected { peer, .. } => Ok(peer.into()),
                    _ => Err(ErrorCode::InvalidState),
                },))
            },
        )?;
        // No peer in memory goes away without closing its connections, so there is none to probe.
        linker.func_wrap(
            "[method]tcp-socket.set-keep-alive-enabled",
            |_, _: (Resource<Tcp>, bool)| -> Answer<()> { Ok((Ok(()),)) },
        )
    }

    /// Returns the addresses of `name`, a DNS name or an IP address.
    fn resolve(&self, name: &str) -> Result<Vec<IpAddress>, LookupError> {
        let resolved = match name.parse::<IpAddr>() {
            Ok(address) => vec![address],
            Err(_) => (self.vendors.resolve(name)).map_err(|_| LookupError::NameUnresolvable)?,
        };
        let addresses = resolved.iter().map(|address| address.to_canonical().into());
        Ok(addresses.collect())
    }
}

/// Returns the TCP socket `socket` of the store whose data is `state`.
fn get<'a, T: WasiView>(state: &'a mut T, socket: &Resource<Tcp>) -> wasmtime::Result<&'a mut Tcp> {
    Ok(state.ctx().table.get_mut(socket)?)
}

/// A TCP socket.
struct Tcp {
    family: IpAddressFamily,
    phase: Phase,
}

/// Where a TCP socket is in its life.
enum Phase {
    /// Created, and not bound.
    Unbound,
    /// Bound to an address, on which it listens once it listens.
    Bound(SocketAddr),
    /// Listening on an address.
    Listening(SocketAddr),
    /// Connected, with each direction until `receive` or `send` takes it.
    Connected {
        local: SocketAddr,
        peer: SocketAddr,
        received: Option<ReadHalf<DuplexStream>>,
        sent: Option<WriteHalf<DuplexStream>>,
    },
    /// Closed by a failed connect.
    Closed,
}

impl From<Connection> for Phase {
    fn from(connection: Connection) -> Phase {
        let (received, sent) = tokio::io::split(connection.io);
        Phase::Connected {
            local: connection.local,
            peer: connection.peer,
            received: Some(received),
            sent: Some(sent),
        }
    }
}

impl Tcp {
    /// Returns whether `address` is of the socket's family.
    fn has(&self, address: SocketAddr) -> bool {
        address.is_ipv4() == (self.family == IpAddressFamily::Ipv4)
    }

    /// Binds the socket to `address`.
    fn bind(&mut self, address: SocketAddr) -> Result<(), ErrorCode> {
        if !self.has(address) {
            return Err(ErrorCode::InvalidArgument);
        }
        if !matches!(self.phase, Phase::Unbound) {
            return Err(ErrorCode::InvalidState);
        }
        self.phase = Phase::Bound(address);
        Ok(())
    }

    /// Connects the socket to `address` over the network that `reach` reaches.
    fn connect(&mut self, reach: &Reach, address: SocketAddr) -> Result<(), ErrorCode> {
        if !self.has(address) || address.ip().is_unspecified() || address.port() == 0 {
            return Err(ErrorCode::InvalidArgument);
        }
        if !matches!(self.phase, Phase::Unbound | Phase::Bound(_)) {
            return Err(ErrorCode::InvalidState);
        }
        self.phase = Phase::Closed;
        self.phase = reach.net.connect(&reach.place, address)?.into();
        Ok(())
    }

    /// Listens on the address the socket is bound to, or on every address of its family.
    fn listen(&mut self, reach: &Reach) -> Result<Accepting, ErrorCode> {
        let address = match self.phase {
            Phase::Bound(address) => address,
            Phase::Unbound if self.family == IpAddressFamily::Ipv4 => ([0; 4], 0).into(),
            Phase::Unbound => ([0; 16], 0).into(),
            _ => return Err(ErrorCode::InvalidState),
        };
        let listener = reach.net.listen(&reach.place, address)?;
        self.phase = Phase::Listening(listener.local);
        Ok(Accepting {
            accepted: listener.accepted,
            family: self.family,
        })
    }
}

/// `send`: sends `data` on the connection of `socket`.
fn send<T: WasiView + 'static>(
    mut store: StoreContextMut<'_, T>,
    (socket, mut data): (Resource<Tcp>, StreamReader<u8>),
) -> wasmtime::Result<(End,)> {
    let (failed, end) = oneshot::channel();
    let sent = match &mut get(store.data_mut(), &socket)?.phase {
        Phase::Connected { sent, .. } => sent.take(),
        _ => None,
    };
    if let Some(sent) = sent {
        let failed = Some(failed);
        data.pipe(&mut store, Sending { sent, failed })?;
    } else {
        data.close(&mut store)?;
        drop(failed.send(ErrorCode::InvalidState));
    }
    Ok((ended(store, end)?,))
}

/// `receive`: returns the bytes that the connection of `socket` receives, and their end.
fn receive<T: WasiView + 'static>(
    mut store: StoreContextMut<'_, T>,
    (socket,): (Resource<Tcp>,),
) -> wasmtime::Result<((StreamReader<u8>, End),)> {
    let (failed, end) = oneshot::channel();
    let received = match &mut get(store.data_mut(), &socket)?.phase {
        Phase::Connected { received, .. } => received.take(),
        _ => None,
    };
    let stream = if let Some(received) = received {
        let _failed = failed;
        StreamReader::new(&mut store, Receiving { received, _failed })?
    } else {
        drop(failed.send(ErrorCode::InvalidState));
        StreamReader::new(&mut store, std::iter::empty())?
    };
    Ok(((stream, ended(store, end)?),))
}

/// Returns the end of a direction of a connection: the error that `failed` sends, or `ok` once its
/// sender is dropped.
fn ended<T: 'static>(
    store: StoreContextMut<'_, T>,
    failed: oneshot::Receiver<ErrorCode>,
) -> wasmtime::Result<End> {
    let ended = async { wasmtime::error::Ok(failed.await.map_or(Ok(()), Err)) };
    FutureReader::new(store, ended)
}

/// The stream of a listening socket's accepted connections, each a connected socket.
struct Accepting {
    accepted: mpsc::UnboundedReceiver<Connection>,
    family: IpAddressFamily,
}

impl<T: WasiView + 'static> StreamProducer<T> for Accepting {
    type Item = Resource<Tcp>;
    type Buffer = Option<Resource<Tcp>>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, T>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        Poll::Ready(Ok(match self.accepted.poll_recv(cx) {
            Poll::Ready(Some(connection)) => {
                let (family, phase) = (self.family, connection.into());
                let accepted = store.data_mut().ctx().table.push(Tcp { family, phase })?;
                destination.set_buffer(Some(accepted));
                StreamResult::Completed
            }
            Poll::Ready(None) => StreamResult::Dropped,
            Poll::Pending if finish => StreamResult::Cancelled,
            Poll::Pending => return Poll::Pending,
        }))
    }
}

/// The bytes a connection receives. A connection in memory only ends, so nothing is sent on
/// `_failed`.
struct Receiving {
    received: ReadHalf<DuplexStream>,
    _failed: oneshot::Sender<ErrorCode>,
}

impl<T> StreamProducer<T> for Receiving {
    type Item = u8;
    type Buffer = BytesMut;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _: StoreContextMut<'a, T>,
        mut destination: Destination<'a, u8, BytesMut>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut read = BytesMut::with_capacity(CAPACITY);
        let received = Pin::new(&mut self.received);
        Poll::Ready(Ok(
            match tokio_util::io::poll_read_buf(received, cx, &mut read) {
                Poll::Ready(Ok(0) | Err(_)) => StreamResult::Dropped,
                Poll::Ready(Ok(_)) => {
                    destination.set_buffer(read);
                    StreamResult::Completed
                }
                Poll::Pending if finish => StreamResult::Cancelled,
                Poll::Pending => return Poll::Pending,
            },
        ))
    }
}

/// The bytes a connection sends, whose sending side is shut down once they end.
struct Sending {
    sent: WriteHalf<DuplexStream>,
    /// Sends the error that stops the bytes.
    failed: Option<oneshot::Sender<ErrorCode>>,
}

impl Drop for Sending {
    fn drop(&mut self) {
        // A connection in memory shuts down its sending side at once, so one poll does it.
        let mut cx = Context::from_waker(Waker::noop());
        drop(Pin::new(&mut self.sent).poll_shutdown(&mut cx));
    }
}

impl<T> StreamConsumer<T> for Sending {
    type Item = u8;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        store: StoreContextMut<'_, T>,
        source: Source<'_, u8>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut source = source.as_direct(store);
        let bytes = source.remaining()?;
        if bytes.is_empty() {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        Poll::Ready(Ok(match Pin::new(&mut self.sent).poll_write(cx, bytes) {
            Poll::Ready(Ok(written)) => {
                source.mark_read(written);
                StreamResult::Completed
            }
            Poll::Ready(Err(error)) => {
                if let Some(failed) = self.failed.take() {
                    drop(failed.send(error.into()));
                }
                StreamResult::Dropped
            }
            Poll::Pending if finish => StreamResult::Cancelled,
            Poll::Pending => return Poll::Pending,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use schema::interface::sockets::TYPES;
    use schema::test::root;
    use wasmtime::component::{Component, ResourceTable};
    use wasmtime::{Config, Engine};
    use wasmtime_wasi::{WasiCtx, WasiCtxView};

    use super::*;
    use crate::Vendors;
    use crate::acme::{Directory, First};

    /// A component's store, with nothing but its resources.
    struct Table(WasiCtx, ResourceTable);

    impl WasiView for Table {
        fn ctx(&mut self) -> WasiCtxView<'_> {
            WasiCtxView {
                ctx: &mut self.0,
                table: &mut self.1,
            }
        }
    }

    #[test]
    fn a_component_that_calls_a_function_the_network_lacks_is_told_which() {
        let mut config = Config::new();
        config.wasm_component_model_async(true);
        let engine = Engine::new(&config).expect("an engine");
        let mut linker = Linker::<Table>::new(&engine);
        wasmtime_wasi::p3::sockets::add_to_linker(&mut linker).expect("wasmtime-wasi's links");
        linker.allow_shadowing(true);
        let directory = Directory::new(First::Lasting, &root(1), Duration::from_hours(24 * 400));
        let reach = Reach {
            net: Arc::default(),
            place: "a".to_owned(),
            vendors: Arc::new(Vendors::new(0, directory)),
        };
        reach.link(&mut linker, &TYPES).expect("the network links");
        let component = format!(
            r#"(component (import "{TYPES}" (instance
                (export "tcp-socket" (type $tcp (sub resource)))
                (export "[method]tcp-socket.get-is-listening"
                    (func (param "self" (borrow $tcp)) (result bool))))))"#
        );
        let component = Component::new(&engine, component).expect("a component");
        let linked = linker.instantiate_pre(&component).map(drop);
        let refused = format!("{:#}", linked.expect_err("it does not link"));
        assert!(refused.contains("tcp-socket.get-is-listening"), "{refused}");
    }
}
