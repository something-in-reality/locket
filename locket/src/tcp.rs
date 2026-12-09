//! TCP through `wasi:sockets`: a [`Listener`] on an address of either family, and a connection
//! ([`Tcp`]) as tokio's `AsyncRead` and `AsyncWrite`, whose bytes read may be put back.
//!
//! The component's grant `sockets` names the ports it listens on and the addresses it connects
//! to; the kernel refuses any other.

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

/// The bytes one read from a socket asks for.
const READ: usize = 64 * 1024;

/// Why a socket failed: `wasi:sockets`' error code.
#[derive(Debug, thiserror::Error)]
#[error("socket failed: {0:?}")]
pub struct SocketError(pub ErrorCode);

/// A socket listening on one address: the connections it accepts.
pub struct Listener {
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
    /// Returns [`SocketError`] where the address cannot be listened on: the component's grant
    /// does not name its port, or another socket holds it.
    pub fn bind(address: SocketAddr) -> Result<Listener, SocketError> {
        let address = socket_address(address);
        let listen = || -> Result<StreamReader<TcpSocket>, ErrorCode> {
            let socket = TcpSocket::create(family(&address))?;
            socket.bind(address)?;
            socket.listen()
        };
        Ok(Listener {
            accepted: listen().map_err(SocketError)?,
        })
    }

    /// Returns the next connection accepted; `None` once the listener ends.
    pub async fn accept(&mut self) -> Option<Tcp> {
        self.accepted.next().await.map(Tcp::new)
    }
}

/// Returns `address` as `wasi:sockets` names it.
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

/// Returns `address`, as `wasi:sockets` names it, as std's.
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

/// A read of the received stream in flight; its output is the stream and what it read.
type Reading = Pin<Box<dyn Future<Output = (StreamReader<u8>, StreamResult, Vec<u8>)>>>;

/// A write of the sent stream in flight; its output is the stream and what the peer did not take.
type Writing = Pin<Box<dyn Future<Output = (StreamWriter<u8>, Vec<u8>)>>>;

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

/// A connected socket: its received stream read a buffer at a time, and the stream it sends
/// written one buffer behind the caller.
pub struct Tcp {
    read: Read,
    buffer: Vec<u8>,
    position: usize,
    write: Write,
    // The socket and the futures of its two directions live as long as the connection.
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
    /// Returns the connection to `address`.
    ///
    /// # Errors
    ///
    /// Returns [`SocketError`] where the address cannot be connected to.
    pub async fn connect(address: SocketAddr) -> Result<Tcp, SocketError> {
        let address = socket_address(address);
        let socket = TcpSocket::create(family(&address)).map_err(SocketError)?;
        socket.connect(address).await.map_err(SocketError)?;
        Ok(Tcp::new(socket))
    }

    /// Returns the address of the connection's peer.
    ///
    /// # Errors
    ///
    /// Returns [`SocketError`] where the socket is no longer connected.
    pub fn peer(&self) -> Result<SocketAddr, SocketError> {
        let address = self.socket.get_remote_address().map_err(SocketError)?;
        Ok(socket_addr(address))
    }

    /// Returns the address of this end of the connection: the address the peer reached.
    ///
    /// # Errors
    ///
    /// Returns [`SocketError`] where the socket is no longer bound.
    pub fn local(&self) -> Result<SocketAddr, SocketError> {
        let address = self.socket.get_local_address().map_err(SocketError)?;
        Ok(socket_addr(address))
    }

    /// Puts `bytes` back before what is yet to be read: the next reads return them first.
    ///
    /// A server that reads a protocol's first message to decide how to serve the connection, as
    /// a ClientHello's name, puts the message back for whatever serves it.
    pub fn unread(&mut self, bytes: &[u8]) {
        let mut buffer = Vec::with_capacity(bytes.len() + self.buffer.len() - self.position);
        buffer.extend_from_slice(bytes);
        buffer.extend_from_slice(&self.buffer[self.position..]);
        self.buffer = buffer;
        self.position = 0;
    }

    /// Returns the connection of `socket`, connected or accepted.
    fn new(socket: TcpSocket) -> Tcp {
        let (received, receiving) = socket.receive();
        let (writer, reader) = wit_stream::new::<u8>();
        let sent = socket.send(reader);
        Tcp {
            read: Read::Idle(received),
            buffer: Vec::new(),
            position: 0,
            write: Write::Idle(writer),
            socket,
            _received: receiving,
            _sent: sent,
        }
    }

    /// Drives the write in flight to its end.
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

impl AsyncRead for Tcp {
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

impl AsyncWrite for Tcp {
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
        // Dropping the writer ends the stream the socket sends, which sends its FIN.
        this.write = Write::Closed;
        Poll::Ready(Ok(()))
    }
}
