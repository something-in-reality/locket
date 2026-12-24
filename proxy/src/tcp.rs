//! TCP through `wasi:sockets`, and the connections that another host's proxy carries, as tokio's
//! `AsyncRead` and `AsyncWrite`.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::Bytes;
use futures::future::LocalBoxFuture;
use futures::stream::{self, LocalBoxStream, StreamExt as _};
use locket::sockets::{family, socket_addr, socket_address};
use tokio::io::{AsyncWrite, Join, join};
use tokio::sync::Semaphore;
use tokio_util::io::StreamReader as Reader;
use wasip3::sockets::types::{ErrorCode, TcpSocket};
use wasip3::wit_stream;
use wit_bindgen::{FutureReader, StreamReader, StreamResult, StreamWriter};

const READ: usize = 64 * 1024;

pub(crate) type Connection = Join<Received, Sent>;

pub(crate) type Received = Reader<LocalBoxStream<'static, io::Result<Bytes>>, Bytes>;

/// The sending half of a connection. It writes one buffer behind the caller.
pub(crate) struct Sent {
    write: Write,
    _socket: Option<Socket>,
}

enum Write {
    Idle(StreamWriter<u8>),
    /// Its output is the stream and the bytes not accepted.
    Writing(LocalBoxFuture<'static, (StreamWriter<u8>, Vec<u8>)>),
    Closed,
}

/// A socket and the futures of both its directions, which its connection keeps for as long as it
/// lives.
struct Socket {
    _socket: TcpSocket,
    _directions: [FutureReader<Result<(), ErrorCode>>; 2],
}

/// Returns the connection over two streams of bytes.
pub(crate) fn connection(received: StreamReader<u8>, sent: StreamWriter<u8>) -> Connection {
    over(received, sent, None)
}

fn over(received: StreamReader<u8>, sent: StreamWriter<u8>, socket: Option<Socket>) -> Connection {
    let chunks = stream::unfold(received, async |mut received| {
        let (result, chunk) = received.read(Vec::with_capacity(READ)).await;
        (result != StreamResult::Dropped).then(|| (Ok(Bytes::from(chunk)), received))
    });
    let sent = Sent {
        write: Write::Idle(sent),
        _socket: socket,
    };
    join(Reader::new(chunks.boxed_local()), sent)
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
    let (writer, reader) = wit_stream::new::<u8>();
    let sending = socket.send(reader);
    let socket = Socket {
        _socket: socket,
        _directions: [receiving, sending],
    };
    over(received, writer, Some(socket))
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
