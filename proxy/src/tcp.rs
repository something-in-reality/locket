//! TCP through `wasi:sockets`, as tokio's `AsyncRead` and `AsyncWrite`.

use std::fmt;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use locket::sockets::{family, socket_addr, socket_address};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use wasip3::sockets::types::{ErrorCode, TcpSocket};
use wasip3::wit_stream;
use wit_bindgen::{FutureReader, StreamReader, StreamResult, StreamWriter};

use crate::io::Count;

const READ: usize = 64 * 1024;

pub(crate) struct Listener {
    accepted: StreamReader<TcpSocket>,
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listener").finish_non_exhaustive()
    }
}

impl Listener {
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

    /// Serves each connection as a task that `serve` returns, for as long as the component runs. One beyond
    /// the most of `count` is closed as it is accepted.
    pub(crate) fn serve<F: Future<Output = ()> + 'static>(
        mut self,
        count: &'static Count,
        serve: impl Fn(Tcp) -> F + 'static,
    ) {
        wit_bindgen::spawn_local(async move {
            while let Some(socket) = self.accepted.next().await {
                let Some(counted) = count.one() else {
                    continue;
                };
                let served = serve(Tcp::new(socket));
                wit_bindgen::spawn_local(async move {
                    served.await;
                    drop(counted);
                });
            }
        });
    }
}

/// A pending read, whose output is the stream and the bytes read.
type Reading = Pin<Box<dyn Future<Output = (StreamReader<u8>, StreamResult, Vec<u8>)> + Send>>;

/// A pending write, whose output is the stream and the bytes not accepted.
type Writing = Pin<Box<dyn Future<Output = (StreamWriter<u8>, Vec<u8>)> + Send>>;

enum Read {
    Idle(StreamReader<u8>),
    Reading(Reading),
    Ended,
}

enum Write {
    Idle(StreamWriter<u8>),
    Writing(Writing),
    Closed,
}

/// A connection over two streams of bytes, such as one that another component carries. It writes one buffer
/// behind the caller.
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
    pub(crate) fn new(received: StreamReader<u8>, sent: StreamWriter<u8>) -> Duplex {
        Duplex {
            read: Read::Idle(received),
            buffer: Vec::new(),
            position: 0,
            write: Write::Idle(sent),
        }
    }

    /// Has the next reads return `bytes` first.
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

/// A connected socket. It keeps the socket and the futures of both directions for as long as the connection
/// lives.
pub(crate) struct Tcp {
    duplex: Duplex,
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
    pub(crate) async fn connect(address: SocketAddr) -> Result<Tcp, ErrorCode> {
        let address = socket_address(address);
        let socket = TcpSocket::create(family(&address))?;
        socket.connect(address).await?;
        Ok(Tcp::new(socket))
    }

    pub(crate) fn peer(&self) -> Result<SocketAddr, ErrorCode> {
        let address = self.socket.get_remote_address()?;
        Ok(socket_addr(address))
    }

    /// Returns the address of this end, to which the peer connected.
    pub(crate) fn local(&self) -> Result<SocketAddr, ErrorCode> {
        let address = self.socket.get_local_address()?;
        Ok(socket_addr(address))
    }

    pub(crate) fn unread(&mut self, bytes: &[u8]) {
        self.duplex.unread(bytes);
    }

    /// Returns the connection of `socket`, whose peer is probed while it is idle, so that one that is gone
    /// without closing it ends.
    fn new(socket: TcpSocket) -> Tcp {
        if let Err(code) = socket.set_keep_alive_enabled(true) {
            eprintln!("failed to have a connection's peer probed: {code}");
        }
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
