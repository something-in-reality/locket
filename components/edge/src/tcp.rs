//! TCP through `wasi:sockets`: a [`Listener`] on an address of either family, and a connection
//! ([`Tcp`]) that implements tokio's `AsyncRead` and `AsyncWrite`, and to which bytes already read
//! can be returned. A [`Duplex`] is the same over any pair of streams, such as a connection that
//! another component carries.
//!
//! Only a component with the `sockets` grant opens a socket; the kernel refuses every other.

use std::fmt;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use wasip3::sockets::types::{
    ErrorCode, IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, Ipv6SocketAddress, TcpSocket,
};
use wasip3::wit_stream;
use wit_bindgen::{FutureReader, StreamReader, StreamResult, StreamWriter};

/// The number of bytes requested by one read from a socket.
const READ: usize = 64 * 1024;

/// A socket listening on one address, which yields the connections it accepts.
pub(crate) struct Listener {
    accepted: StreamReader<TcpSocket>,
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listener").finish_non_exhaustive()
    }
}

impl Listener {
    /// Listens on `address`.
    ///
    /// # Errors
    ///
    /// Returns the [`ErrorCode`] of `wasi:sockets` if the component cannot listen on the address:
    /// its grant does not name the port, or another socket is bound to it.
    pub(crate) fn bind(address: SocketAddr) -> Result<Listener, ErrorCode> {
        let address = socket_address(address);
        let listen = || -> Result<StreamReader<TcpSocket>, ErrorCode> {
            let socket = TcpSocket::create(family(&address))?;
            socket.bind(address)?;
            socket.listen()
        };
        Ok(Listener {
            accepted: listen()?,
        })
    }

    /// Serves each connection the listener accepts with the task `serve` returns for it, for as
    /// long as the component runs.
    pub(crate) fn serve<F: Future<Output = ()> + 'static>(
        mut self,
        serve: impl Fn(Tcp) -> F + 'static,
    ) {
        wit_bindgen::spawn_local(async move {
            while let Some(socket) = self.accepted.next().await {
                wit_bindgen::spawn_local(serve(Tcp::new(socket)));
            }
        });
    }
}

/// Converts `address` to the `wasi:sockets` type.
fn socket_address(address: SocketAddr) -> IpSocketAddress {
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

/// Converts `address` from the `wasi:sockets` type to the std type.
fn socket_addr(address: IpSocketAddress) -> SocketAddr {
    match address {
        IpSocketAddress::Ipv4(address) => {
            let (a, b, c, d) = address.address;
            SocketAddr::from(([a, b, c, d], address.port))
        }
        IpSocketAddress::Ipv6(address) => {
            let (a, b, c, d, e, f, g, h) = address.address;
            let ip = std::net::Ipv6Addr::new(a, b, c, d, e, f, g, h);
            let v6 =
                std::net::SocketAddrV6::new(ip, address.port, address.flow_info, address.scope_id);
            SocketAddr::V6(v6)
        }
    }
}

/// Returns the family of `address`.
fn family(address: &IpSocketAddress) -> IpAddressFamily {
    match address {
        IpSocketAddress::Ipv4(_) => IpAddressFamily::Ipv4,
        IpSocketAddress::Ipv6(_) => IpAddressFamily::Ipv6,
    }
}

/// A pending read of the received stream, whose output is the stream and the bytes read.
type Reading = Pin<Box<dyn Future<Output = (StreamReader<u8>, StreamResult, Vec<u8>)> + Send>>;

/// A pending write of the sent stream, whose output is the stream and the bytes not accepted.
type Writing = Pin<Box<dyn Future<Output = (StreamWriter<u8>, Vec<u8>)> + Send>>;

/// The received stream of a connection.
enum Read {
    Idle(StreamReader<u8>),
    Reading(Reading),
    Ended,
}

/// The sent stream of a connection.
enum Write {
    Idle(StreamWriter<u8>),
    Writing(Writing),
    Closed,
}

/// A connection over two streams of bytes: the stream it receives, read one buffer at a time, and
/// the stream it sends, written one buffer behind the caller. Shutting it down ends the stream it
/// sends.
pub(crate) struct Duplex {
    read: Read,
    buffer: Vec<u8>,
    position: usize,
    write: Write,
}

impl fmt::Debug for Duplex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Duplex").finish_non_exhaustive()
    }
}

impl Duplex {
    /// Returns the connection that reads `received` and writes `sent`.
    pub(crate) fn new(received: StreamReader<u8>, sent: StreamWriter<u8>) -> Duplex {
        Duplex {
            read: Read::Idle(received),
            buffer: Vec::new(),
            position: 0,
            write: Write::Idle(sent),
        }
    }

    /// Inserts `bytes` before the unread data, so the next reads return them first.
    ///
    /// A server that reads the first message of a protocol to decide how to serve the
    /// connection, such as the server name in a ClientHello, returns the message so that the
    /// handler that serves the connection reads it.
    pub(crate) fn unread(&mut self, bytes: &[u8]) {
        let mut buffer = Vec::with_capacity(bytes.len() + self.buffer.len() - self.position);
        buffer.extend_from_slice(bytes);
        buffer.extend_from_slice(&self.buffer[self.position..]);
        self.buffer = buffer;
        self.position = 0;
    }

    /// Drives the pending write to completion.
    fn poll_written(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Write::Writing(writing) = &mut self.write {
            let (writer, unwritten) = ready!(writing.as_mut().poll(cx));
            if !unwritten.is_empty() {
                self.write = Write::Closed;
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            self.write = Write::Idle(writer);
        }
        Poll::Ready(Ok(()))
    }
}

/// A connected socket: a [`Duplex`] over the streams the socket receives and sends.
pub(crate) struct Tcp {
    duplex: Duplex,
    // The socket and the futures of both directions are kept for the lifetime of the connection.
    socket: TcpSocket,
    _received: FutureReader<Result<(), ErrorCode>>,
    _sent: FutureReader<Result<(), ErrorCode>>,
}

impl fmt::Debug for Tcp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tcp").finish_non_exhaustive()
    }
}

impl Tcp {
    /// Connects to `address`.
    ///
    /// # Errors
    ///
    /// Returns the [`ErrorCode`] of `wasi:sockets` if the connection fails.
    pub(crate) async fn connect(address: SocketAddr) -> Result<Tcp, ErrorCode> {
        let address = socket_address(address);
        let socket = TcpSocket::create(family(&address))?;
        socket.connect(address).await?;
        Ok(Tcp::new(socket))
    }

    /// Returns the address of the connection's peer.
    ///
    /// # Errors
    ///
    /// Returns the [`ErrorCode`] of `wasi:sockets` if the socket is no longer connected.
    pub(crate) fn peer(&self) -> Result<SocketAddr, ErrorCode> {
        let address = self.socket.get_remote_address()?;
        Ok(socket_addr(address))
    }

    /// Returns the address of this end of the connection, which is the address the peer
    /// connected to.
    ///
    /// # Errors
    ///
    /// Returns the [`ErrorCode`] of `wasi:sockets` if the socket is no longer bound.
    pub(crate) fn local(&self) -> Result<SocketAddr, ErrorCode> {
        let address = self.socket.get_local_address()?;
        Ok(socket_addr(address))
    }

    /// Inserts `bytes` before the unread data, so the next reads return them first
    /// ([`Duplex::unread`]).
    pub(crate) fn unread(&mut self, bytes: &[u8]) {
        self.duplex.unread(bytes);
    }

    /// Returns the connection for `socket`, which is connected or accepted.
    fn new(socket: TcpSocket) -> Tcp {
        let (received, receiving) = socket.receive();
        let (writer, reader) = wit_stream::new::<u8>();
        let sent = socket.send(reader);
        Tcp {
            duplex: Duplex::new(received, writer),
            socket,
            _received: receiving,
            _sent: sent,
        }
    }
}

impl AsyncRead for Tcp {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().duplex).poll_read(cx, out)
    }
}

impl AsyncWrite for Tcp {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().duplex).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().duplex).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().duplex).poll_shutdown(cx)
    }
}

impl AsyncRead for Duplex {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if this.position < this.buffer.len() {
                let length = out.remaining().min(this.buffer.len() - this.position);
                out.put_slice(&this.buffer[this.position..this.position + length]);
                this.position += length;
                return Poll::Ready(Ok(()));
            }
            match std::mem::replace(&mut this.read, Read::Ended) {
                Read::Ended => return Poll::Ready(Ok(())),
                Read::Idle(mut reader) => {
                    let mut buffer = std::mem::take(&mut this.buffer);
                    this.read = Read::Reading(Box::pin(async move {
                        buffer.clear();
                        buffer.reserve(READ);
                        let (result, buffer) = reader.read(buffer).await;
                        (reader, result, buffer)
                    }));
                }
                Read::Reading(mut reading) => match reading.as_mut().poll(cx) {
                    Poll::Pending => {
                        this.read = Read::Reading(reading);
                        return Poll::Pending;
                    }
                    Poll::Ready((reader, result, buffer)) => {
                        this.buffer = buffer;
                        this.position = 0;
                        this.read = match result {
                            StreamResult::Dropped => Read::Ended,
                            _ => Read::Idle(reader),
                        };
                    }
                },
            }
        }
    }
}

impl AsyncWrite for Duplex {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        ready!(this.poll_written(cx))?;
        let Write::Idle(mut writer) = std::mem::replace(&mut this.write, Write::Closed) else {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        };
        let data = data.to_vec();
        let length = data.len();
        this.write = Write::Writing(Box::pin(async move {
            let unwritten = writer.write_all(data).await;
            (writer, unwritten)
        }));
        Poll::Ready(Ok(length))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().poll_written(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_written(cx))?;
        // Dropping the writer ends the stream that the socket sends, which sends a FIN.
        this.write = Write::Closed;
        Poll::Ready(Ok(()))
    }
}
