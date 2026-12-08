//! TCP through `wasi:sockets`: a listener ([`listen`]), a connection as tokio's `AsyncRead` and
//! `AsyncWrite` ([`Tcp`]), and a connection after the bytes already read from it ([`Replayed`]).

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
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
pub(crate) struct SocketError(pub(crate) ErrorCode);

/// Returns the sockets accepted on every address of `port`, IPv4's and IPv6's: one stream each.
///
/// # Errors
///
/// Returns [`SocketError`] where either address cannot be listened on.
pub(crate) fn listen(port: u16) -> Result<[StreamReader<TcpSocket>; 2], SocketError> {
    let unspecified = |ip: IpAddr| -> Result<StreamReader<TcpSocket>, ErrorCode> {
        let address = socket_address(SocketAddr::new(ip, port));
        let socket = TcpSocket::create(family(&address))?;
        socket.bind(address)?;
        socket.listen()
    };
    let v4 = unspecified(IpAddr::from([0, 0, 0, 0])).map_err(SocketError)?;
    let v6 = unspecified(IpAddr::from([0; 16])).map_err(SocketError)?;
    Ok([v4, v6])
}

/// Returns the connection to `address`.
///
/// # Errors
///
/// Returns [`SocketError`] where the address cannot be connected to.
pub(crate) async fn connect(address: SocketAddr) -> Result<Tcp, SocketError> {
    let address = socket_address(address);
    let socket = TcpSocket::create(family(&address)).map_err(SocketError)?;
    socket.connect(address).await.map_err(SocketError)?;
    Ok(Tcp::new(socket))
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

/// Returns the family of `address`.
fn family(address: &IpSocketAddress) -> IpAddressFamily {
    match address {
        IpSocketAddress::Ipv4(_) => IpAddressFamily::Ipv4,
        IpSocketAddress::Ipv6(_) => IpAddressFamily::Ipv6,
    }
}

type Reading = Pin<Box<dyn Future<Output = (StreamReader<u8>, StreamResult, Vec<u8>)>>>;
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
    /// A write in flight; its output is the writer and what the peer did not take.
    Writing(Writing),
    Closed,
}

/// A connected socket: its received stream read a buffer at a time, and the stream it sends
/// written one buffer behind the caller.
pub(crate) struct Tcp {
    read: Read,
    buffer: Vec<u8>,
    position: usize,
    write: Write,
    // The socket and the futures of its two directions live as long as the connection.
    _socket: TcpSocket,
    _received: FutureReader<Result<(), ErrorCode>>,
    _sent: FutureReader<Result<(), ErrorCode>>,
}

impl std::fmt::Debug for Tcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tcp").finish_non_exhaustive()
    }
}

impl Tcp {
    /// Returns the connection of `socket`, connected or accepted.
    pub(crate) fn new(socket: TcpSocket) -> Tcp {
        let (received, receiving) = socket.receive();
        let (writer, reader) = wit_stream::new::<u8>();
        let sent = socket.send(reader);
        Tcp {
            read: Read::Idle(received),
            buffer: Vec::new(),
            position: 0,
            write: Write::Idle(writer),
            _socket: socket,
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

/// `inner`, after the bytes already read from it.
#[derive(Debug)]
pub(crate) struct Replayed<T> {
    /// The bytes read.
    pub(crate) read: Vec<u8>,
    /// How many of them have been replayed.
    pub(crate) position: usize,
    /// The connection they were read from.
    pub(crate) inner: T,
}

impl<T: AsyncRead + Unpin> AsyncRead for Replayed<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.position < this.read.len() {
            let length = out.remaining().min(this.read.len() - this.position);
            out.put_slice(&this.read[this.position..this.position + length]);
            this.position += length;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, out)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Replayed<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
