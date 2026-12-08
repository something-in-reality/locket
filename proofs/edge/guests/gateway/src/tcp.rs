//! A `wasi:sockets` TCP connection as tokio's `AsyncRead` and `AsyncWrite` ([`Tcp`]), the bytes of
//! a ClientHello read ahead replayed before it ([`Replayed`]), and tokio's I/O as hyper's ([`Io`]).

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use wasip3::sockets::types::TcpSocket;
use wasip3::wit_stream;
use wit_bindgen::{FutureReader, StreamReader, StreamResult, StreamWriter};

/// The bytes one read from the socket asks for.
const READ: usize = 64 * 1024;

type Reading = Pin<Box<dyn Future<Output = (StreamReader<u8>, StreamResult, Vec<u8>)>>>;
type Writing = Pin<Box<dyn Future<Output = (StreamWriter<u8>, Vec<u8>)>>>;

enum Read {
    Idle(StreamReader<u8>),
    Reading(Reading),
    Ended,
}

enum Write {
    Idle(StreamWriter<u8>),
    /// A write in flight; its output is the writer and what the peer did not take.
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
    _socket: TcpSocket,
    _received: FutureReader<Result<(), wasip3::sockets::types::ErrorCode>>,
    _sent: FutureReader<Result<(), wasip3::sockets::types::ErrorCode>>,
}

impl Tcp {
    /// Returns the connection of `socket`, connected or accepted.
    pub fn new(socket: TcpSocket) -> Tcp {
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
                    let buffer = std::mem::take(&mut this.buffer);
                    this.read = Read::Reading(Box::pin(async move {
                        let mut buffer = buffer;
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
pub struct Replayed<T> {
    pub read: Vec<u8>,
    pub position: usize,
    pub inner: T,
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

/// tokio's I/O as hyper's.
pub struct Io<T>(pub T);

impl<T: AsyncRead + Unpin> hyper::rt::Read for Io<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut out: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        // SAFETY: the bytes `ReadBuf` reports filled are initialised, and only those are advanced.
        let filled = unsafe {
            let mut buffer = ReadBuf::uninit(out.as_mut());
            ready!(Pin::new(&mut self.get_mut().0).poll_read(cx, &mut buffer))?;
            buffer.filled().len()
        };
        unsafe { out.advance(filled) };
        Poll::Ready(Ok(()))
    }
}

impl<T: AsyncWrite + Unpin> hyper::rt::Write for Io<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().0).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_shutdown(cx)
    }
}
