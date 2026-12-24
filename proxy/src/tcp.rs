//! TCP through `wasi:sockets`, and the connections that another host's proxy carries, as tokio's
//! `AsyncRead` and `AsyncWrite`.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::Bytes;
use futures::future::LocalBoxFuture;
use futures::stream::{self, LocalBoxStream, StreamExt as _};
use locket::Writer;
use locket::sockets::{family, socket_addr, socket_address};
use locket::types::Contents;
use tokio::io::{AsyncWrite, Join, join};
use tokio::sync::Semaphore;
use tokio_util::io::StreamReader as Reader;
use wasip3::sockets::types::{ErrorCode, TcpSocket};
use wit_bindgen::{FutureReader, StreamReader, StreamResult};

const READ: usize = 64 * 1024;

pub(crate) type Connection = Join<Received, Sent>;

pub(crate) type Received = Reader<LocalBoxStream<'static, io::Result<Bytes>>, Bytes>;

/// The sending half of a connection. It writes one buffer behind the caller.
pub(crate) struct Sent {
    write: Write,
    _socket: Option<Socket>,
}

enum Write {
    Idle(Writer),
    /// Its output is the writer, unless nobody reads what it writes.
    Writing(LocalBoxFuture<'static, Option<Writer>>),
    Closed,
}

/// A socket and the future of what it sends, which its connection keeps for as long as it lives.
struct Socket {
    _socket: TcpSocket,
    _sending: FutureReader<Result<(), ErrorCode>>,
}

/// Returns the connection that receives `received` and sends `sent`.
pub(crate) fn carried((received, end): Contents, sent: Writer) -> Connection {
    let cut = |error| io::Error::new(io::ErrorKind::ConnectionReset, error);
    over(received, async move { end.await.map_err(cut) }, sent, None)
}

/// Returns the connection whose received bytes end as `end` says.
fn over(
    received: StreamReader<u8>,
    end: impl Future<Output = io::Result<()>> + 'static,
    sent: Writer,
    socket: Option<Socket>,
) -> Connection {
    let chunks = stream::unfold(received, async |mut received| {
        let (result, chunk) = received.read(Vec::with_capacity(READ)).await;
        (result != StreamResult::Dropped).then(|| (Ok(Bytes::from(chunk)), received))
    });
    let cut = stream::once(end).filter_map(|end| std::future::ready(end.err().map(Err)));
    let sent = Sent {
        write: Write::Idle(sent),
        _socket: socket,
    };
    join(Reader::new(chunks.chain(cut).boxed_local()), sent)
}

pub(crate) async fn connect(address: SocketAddr) -> Result<Connection, ErrorCode> {
    let address = socket_address(address);
    let socket = TcpSocket::create(family(&address))?;
    socket.connect(address).await?;
    Ok(connected(socket))
}

/// Returns the connection of `socket`, whose peer is probed while it is idle, so that one that is gone
/// without closing it ends.
fn connected(socket: TcpSocket) -> Connection {
    if let Err(code) = socket.set_keep_alive_enabled(true) {
        eprintln!("failed to have a connection's peer probed: {code}");
    }
    let (received, receiving) = socket.receive();
    let (sent, writer) = locket::Contents::writer();
    // A socket sends no reset, so what is cut short ends as what is whole.
    let (sent, _) = sent.into_parts();
    let socket = Socket {
        _sending: socket.send(sent),
        _socket: socket,
    };
    let end = async move { receiving.await.map_err(failed) };
    over(received, end, writer, Some(socket))
}

fn failed(code: ErrorCode) -> io::Error {
    let kind = match code {
        ErrorCode::ConnectionReset => io::ErrorKind::ConnectionReset,
        ErrorCode::ConnectionAborted => io::ErrorKind::ConnectionAborted,
        ErrorCode::ConnectionBroken => io::ErrorKind::BrokenPipe,
        ErrorCode::Timeout => io::ErrorKind::TimedOut,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, code)
}

/// Listens on `address`, and serves each connection as a task that `serve` returns, given the client's
/// address and the one it connected to, for as long as the component runs. One beyond the permits of
/// `most` is closed as it is accepted.
pub(crate) fn listen<F: Future<Output = ()> + 'static>(
    address: SocketAddr,
    most: &'static Semaphore,
    serve: impl Fn(Connection, SocketAddr, SocketAddr) -> F + 'static,
) -> Result<(), ErrorCode> {
    let address = socket_address(address);
    let socket = TcpSocket::create(family(&address))?;
    socket.bind(address)?;
    let mut accepted = socket.listen()?;
    wit_bindgen::spawn_local(async move {
        while let Some(socket) = accepted.next().await {
            let Ok(permit) = most.try_acquire() else {
                continue;
            };
            let ends = (socket.get_remote_address(), socket.get_local_address());
            let (Ok(client), Ok(server)) = ends else {
                continue;
            };
            let served = serve(connected(socket), socket_addr(client), socket_addr(server));
            wit_bindgen::spawn_local(async move {
                served.await;
                drop(permit);
            });
        }
    });
    Ok(())
}

impl Sent {
    /// Drives the pending write to completion.
    fn poll_written(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Write::Writing(writing) = &mut self.write {
            let Some(writer) = ready!(writing.as_mut().poll(cx)) else {
                self.write = Write::Closed;
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            };
            self.write = Write::Idle(writer);
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Sent {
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
            writer.write(data).await.ok()?;
            Some(writer)
        }));
        Poll::Ready(Ok(length))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().poll_written(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_written(cx))?;
        // The end of the stream that a socket sends has it send a FIN.
        if let Write::Idle(writer) = std::mem::replace(&mut this.write, Write::Closed) {
            wit_bindgen::spawn_local(writer.finish());
        }
        Poll::Ready(Ok(()))
    }
}
