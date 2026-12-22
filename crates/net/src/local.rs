//! A message over one connection of bytes, such as a Unix socket: how a program of a host reaches
//! its kernel.
//!
//! A connection carries one message and its answer. It is multiplexed by yamux, whose window for
//! each stream keeps a stream that nobody reads from stopping the others. The caller opens the
//! first stream, writes the message's head on it as one frame, and reads the head of the answer.
//! Each stream that the message or its answer carries is a stream of the connection, opened by the
//! side that writes it, with the frames of a stream between two endpoints: its [`StreamName`],
//! whose `message` is 0, its chunks, and its end.
//!
//! The caller closes the connection, once it has dropped each stream of the answer. The other side
//! then drops what it still does for the message. It never closes the connection itself after its
//! answer, because a caller that is still writing would then lose the end of the answer.
//!
//! A [`Line`] bounds what the connections of one user cost.

use std::future::poll_fn;
use std::io;
use std::sync::Arc;
use std::task::{Poll, ready};

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use schema::wire::{Answer, Call, MessageHead, StreamName};
use schema::{Name, Request};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt as _, TokioAsyncReadCompatExt as _};
use tokio_util::task::AbortOnDropHandle;

use crate::frame::{codec, count};
use crate::iroh::{Heads, Read, WINDOW, framed, name, pipe, write_stream};
use crate::{Error, Message, Result};

/// The Unix socket at which the kernel of a host answers its programs. Both NixOS and macOS have
/// `/var/run`, which is emptied at each boot.
pub const SOCKET: &str = "/var/run/locket.sock";

/// The most streams a connection carries at a time: the message's own, and those that it and its
/// answer carry.
const STREAMS: usize = 64;

/// The most connections of one [`Line`] at a time. One more is closed.
const CONNECTIONS: usize = 64;

/// A stream of a connection.
type Stream = Compat<yamux::Stream>;

/// Makes the call `request` on `connection`, a connection to the kernel of the program's host, as the
/// user who runs the program, and returns its answer ([`call`]). The component of `host` answers
/// it, or, where `host` is `None`, the one that the declaration places for this host.
///
/// # Errors
///
/// Returns the function's `error`; [`schema::Error::Retry`] if the connection is cut, or the kernel
/// has no declaration or does not reach the component; and [`schema::Error::Reject`] if the
/// declaration does not connect the user for the call.
pub async fn request<C, R>(
    connection: C,
    host: Option<&Name>,
    request: Message<R>,
) -> schema::Result<Message<R::Response>>
where
    C: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    R: Request,
{
    let request = request.map(|value| {
        schema::encode(&Call {
            host: host.cloned(),
            interface: R::INTERFACE,
            function: R::FUNCTION.to_owned(),
            values: schema::encode(&value),
        })
    });
    let answer = call(connection, request).await?;
    let answer = answer.try_map(|value| schema::decode::<Answer>(&value))?;
    let answer = answer.try_map(|values| values)?;
    Ok(answer.try_map(|values| schema::decode(&values))?)
}

/// Sends `message` on `connection`, and returns its answer. The connection is closed once each
/// stream of the answer is dropped, and each stream of the message is read until then.
///
/// # Errors
///
/// Returns [`Error::Cut`] if the connection is closed before the answer, and [`Error::Limit`] for a
/// message that is too long.
pub async fn call<C>(connection: C, message: Message) -> Result<Message>
where
    C: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let head = head(message.value, &message.streams)?;
    let (streams, arrived, driver) = multiplex(connection, yamux::Mode::Client);
    tokio::spawn(driver);
    let mut stream = streams.open().await?;
    stream.write_all(&head).await.map_err(Error::cut)?;
    let mut tasks = JoinSet::new();
    write(&mut tasks, &streams, message.streams);
    let answer = Heads::default().read(&mut stream).await;
    let (answer, _window, _declared) = answer.map_err(unread)?;
    let pipes = receive(&mut tasks, arrived, answer.streams);
    let open = Arc::new((streams, tasks));
    let pipes = pipes.into_iter().map(|pipe| {
        let open = Arc::clone(&open);
        let kept = pipe.inspect(move |_| {
            let _connection = &open;
        });
        kept.boxed()
    });
    Ok(Message {
        value: answer.value,
        streams: pipes.collect(),
    })
}

/// The connections of one user, and what they may cost together.
#[derive(Debug)]
pub struct Line {
    connections: Semaphore,
    /// The heads of their messages, which together keep the window of one connection between two
    /// endpoints.
    heads: Heads,
}

impl Default for Line {
    fn default() -> Line {
        Line {
            connections: Semaphore::new(CONNECTIONS),
            heads: Heads::default(),
        }
    }
}

impl Line {
    /// Reads the message that arrives on `connection`, answers it with what `handle` returns, and
    /// returns once the caller closes the connection. What `handle` is doing by then is dropped,
    /// and so are the streams of its answer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Limit`] where the user has as many connections as one may, and for a
    /// message or an answer that is too long; and [`Error::Cut`] or [`Error::Decode`] for a
    /// connection that carries no message.
    pub async fn answer<C, F>(&self, connection: C, handle: impl FnOnce(Message) -> F) -> Result<()>
    where
        C: AsyncRead + AsyncWrite + Send + Unpin + 'static,
        F: Future<Output = Message>,
    {
        let limit = Error::Limit { limit: CONNECTIONS };
        let _connection = self.connections.try_acquire().map_err(|_| limit)?;
        let (streams, mut arrived, driver) = multiplex(connection, yamux::Mode::Server);
        let mut driver = AbortOnDropHandle::new(tokio::spawn(driver));
        let answered = async {
            let Some(mut stream) = arrived.recv().await else {
                return Err(Error::cut(io::Error::from(io::ErrorKind::UnexpectedEof)));
            };
            let read = self.heads.read(&mut stream).await;
            let (message, window, _declared) = read.map_err(unread)?;
            let mut tasks = JoinSet::new();
            let message = Message {
                value: message.value,
                streams: receive(&mut tasks, arrived, message.streams),
            };
            let answer = handle(message).await;
            drop(window);
            let head = head(answer.value, &answer.streams)?;
            stream.write_all(&head).await.map_err(Error::cut)?;
            write(&mut tasks, &streams, answer.streams);
            while tasks.join_next().await.is_some() {}
            std::future::pending().await
        };
        tokio::select! {
            answered = answered => answered,
            _ = &mut driver => Ok(()),
        }
    }
}

/// Returns the frame of the head of a message of `value` and `streams`.
///
/// # Errors
///
/// Returns [`Error::Limit`] if it is too long, or carries more streams than a connection.
fn head(value: Vec<u8>, streams: &[BoxStream<'static, schema::Result<Bytes>>]) -> Result<Bytes> {
    if streams.len() >= STREAMS {
        return Err(Error::Limit { limit: STREAMS });
    }
    framed(&MessageHead {
        value,
        streams: count(streams)?,
    })
}

/// Returns the error of a head that was not read.
fn unread(error: Read) -> Error {
    match error {
        Read::Cut(source) => Error::cut(source),
        Read::Frame(error) => error,
    }
}

/// Opens the streams of a connection. The connection closes once each clone is dropped.
#[derive(Clone)]
struct Streams(mpsc::Sender<oneshot::Sender<yamux::Stream>>);

impl Streams {
    /// Opens a stream.
    async fn open(&self) -> Result<Stream> {
        let (sender, opened) = oneshot::channel();
        // A connection that is closed drops the sender, and `opened` ends.
        drop(self.0.send(sender).await);
        Ok(opened.await.map_err(Error::cut)?.compat())
    }
}

/// Returns what opens the streams of `connection`, those the other side opens, and what moves
/// their bytes, until each [`Streams`] is dropped or the other side closes the connection.
fn multiplex<C>(
    connection: C,
    mode: yamux::Mode,
) -> (Streams, mpsc::Receiver<Stream>, impl Future<Output = ()>)
where
    C: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let mut config = yamux::Config::default();
    config.set_max_num_streams(STREAMS);
    config.set_max_connection_receive_window(Some(WINDOW as usize));
    let mut connection = yamux::Connection::new(connection.compat(), config, mode);
    let (open, mut opening) = mpsc::channel::<oneshot::Sender<yamux::Stream>>(1);
    let (arriving, arrived) = mpsc::channel(STREAMS);
    let mut wanted = None;
    let driver = poll_fn(move |cx| {
        loop {
            if wanted.is_none()
                && let Poll::Ready(next) = opening.poll_recv(cx)
            {
                let Some(next) = next else {
                    return connection.poll_close(cx).map(drop);
                };
                wanted = Some(next);
            }
            if wanted.is_some()
                && let Poll::Ready(opened) = connection.poll_new_outbound(cx)
            {
                let (Some(wanted), Ok(opened)) = (wanted.take(), opened) else {
                    return Poll::Ready(());
                };
                drop(wanted.send(opened));
                continue;
            }
            let Some(Ok(stream)) = ready!(connection.poll_next_inbound(cx)) else {
                return Poll::Ready(());
            };
            // One that finds no room is reset: a caller opens as many as it said, and no more.
            drop(arriving.try_send(stream.compat()));
        }
    });
    (Streams(open), arrived, driver)
}

/// Writes each of `pipes` on a stream of its own, in a task of `tasks`, until it ends or its reader
/// drops it.
fn write(
    tasks: &mut JoinSet<()>,
    streams: &Streams,
    pipes: Vec<BoxStream<'static, schema::Result<Bytes>>>,
) {
    for (index, pipe) in (0..).zip(pipes) {
        let streams = streams.clone();
        tasks.spawn(async move {
            let Ok(stream) = streams.open().await else {
                return;
            };
            let (mut reset, stream) = tokio::io::split(stream);
            let mut frames = FramedWrite::new(stream, codec());
            let name = StreamName { message: 0, index };
            let written = tokio::select! {
                written = write_stream(&mut frames, name, pipe) => written.is_ok(),
                _ = reset.read_u8() => false,
            };
            if written {
                drop(frames.into_inner().shutdown().await);
            }
        });
    }
}

/// Returns a pipe of each of the `count` streams that a message carries, among those that arrive.
fn receive(
    tasks: &mut JoinSet<()>,
    mut arrived: mpsc::Receiver<Stream>,
    count: u32,
) -> Vec<BoxStream<'static, schema::Result<Bytes>>> {
    let (mut senders, receivers): (Vec<_>, Vec<_>) = (0..count)
        .map(|_| {
            let (sender, receiver) = oneshot::channel::<FramedRead<_, LengthDelimitedCodec>>();
            (Some(sender), receiver)
        })
        .unzip();
    tasks.spawn(async move {
        while senders.iter().any(Option::is_some)
            && let Some(stream) = arrived.recv().await
        {
            let mut frames = FramedRead::new(stream, codec());
            let named = name(&mut frames).await;
            let index = named.and_then(|name| usize::try_from(name.index).ok());
            let expected = index.and_then(|index| senders.get_mut(index)?.take());
            if let Some(expected) = expected {
                drop(expected.send(frames));
            }
        }
    });
    receivers.into_iter().map(pipe).collect()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::time::Duration;

    use futures::stream;
    use tokio::io::DuplexStream;

    use super::*;

    /// The bytes that a connection of the tests keeps in each direction.
    const BUFFER: usize = 64 << 10;

    /// Returns a stream of `count` chunks of 16 KiB.
    fn chunks(count: usize) -> BoxStream<'static, schema::Result<Bytes>> {
        stream::iter((0..count).map(|_| Ok(Bytes::from(vec![7; 16 << 10])))).boxed()
    }

    /// Returns a stream that never yields, and what ends once it is dropped.
    fn endless() -> (
        BoxStream<'static, schema::Result<Bytes>>,
        oneshot::Receiver<()>,
    ) {
        let (kept, dropped) = oneshot::channel::<()>();
        let pending = stream::poll_fn(move |_| {
            let _kept = &kept;
            Poll::Pending
        });
        (pending.boxed(), dropped)
    }

    /// Returns the number of bytes `pipe` yields.
    async fn length(mut pipe: BoxStream<'static, schema::Result<Bytes>>) -> usize {
        let mut length = 0;
        while let Some(chunk) = pipe.next().await {
            length += chunk.expect("a chunk").len();
        }
        length
    }

    /// Sends `message` to a [`Line`] that answers it with `handle`, and returns the answer with the
    /// task of the line's side.
    async fn answered<F>(
        message: Message,
        handle: impl FnOnce(Message) -> F + Send + 'static,
    ) -> (Message, AbortOnDropHandle<Result<()>>)
    where
        F: Future<Output = Message> + Send,
    {
        let (near, far) = tokio::io::duplex(BUFFER);
        let answering = tokio::spawn(async move { Line::default().answer(far, handle).await });
        let answer = call(near, message).await.expect("an answer");
        (answer, AbortOnDropHandle::new(answering))
    }

    #[tokio::test]
    async fn a_message_is_answered_with_the_streams_of_both() {
        let sent = Message {
            value: b"asked".to_vec(),
            streams: vec![chunks(100), chunks(1)],
        };
        let (answer, _line) = answered(sent, async |message| {
            let [first, second] = <[_; 2]>::try_from(message.streams).ok().expect("two");
            let lengths = futures::join!(length(first), length(second));
            assert_eq!(message.value, b"asked");
            assert_eq!(lengths, (100 << 14, 1 << 14));
            let refused = stream::iter([Err(schema::Error::Reject("no".to_owned()))]);
            Message {
                value: b"answered".to_vec(),
                streams: vec![chunks(100), refused.boxed()],
            }
        })
        .await;
        assert_eq!(answer.value, b"answered");
        let [first, second] = <[_; 2]>::try_from(answer.streams).ok().expect("two");
        assert_eq!(length(first).await, 100 << 14);
        let ended: Vec<_> = second.collect().await;
        assert_eq!(ended, [Err(schema::Error::Reject("no".to_owned()))]);
    }

    #[tokio::test]
    async fn a_stream_that_nobody_reads_holds_up_no_other() {
        let (answer, _line) = answered(Message::from(Vec::new()), async |_| Message {
            value: Vec::new(),
            streams: vec![chunks(200), chunks(200)],
        })
        .await;
        let [_unread, second] = <[_; 2]>::try_from(answer.streams).ok().expect("two");
        assert_eq!(length(second).await, 200 << 14);
    }

    // As `yes | locket run vm true`: the program ends while its input is still written.
    #[tokio::test]
    async fn an_answer_arrives_whole_while_the_message_is_still_written() {
        let yes = stream::repeat_with(|| Ok(Bytes::from_static(&[b'y'; 1024]))).boxed();
        let sent = Message {
            value: Vec::new(),
            streams: vec![yes],
        };
        let (mut answer, line) = answered(sent, async |message| {
            drop(message);
            Message {
                value: Vec::new(),
                streams: vec![chunks(100)],
            }
        })
        .await;
        let answer = answer.streams.pop().expect("a stream");
        assert_eq!(length(answer).await, 100 << 14);
        assert_matches!(line.await, Ok(Ok(())));
    }

    #[tokio::test]
    async fn dropping_the_answer_drops_the_streams_of_both_sides() {
        let (asked, unasked) = endless();
        let (answering, unanswered) = endless();
        let sent = Message {
            value: Vec::new(),
            streams: vec![asked],
        };
        let (answer, line) = answered(sent, async |message| Message {
            value: Vec::new(),
            streams: vec![answering, message.streams.into_iter().next().expect("one")],
        })
        .await;
        drop(answer);
        assert!(unasked.await.is_err());
        assert!(unanswered.await.is_err());
        assert_matches!(line.await, Ok(Ok(())));
    }

    #[tokio::test]
    async fn a_call_that_is_dropped_drops_what_answers_it() {
        let (kept, dropped) = oneshot::channel::<()>();
        let (near, far) = tokio::io::duplex(BUFFER);
        let line = tokio::spawn(async move {
            let handle = async |_| {
                let _kept = kept;
                std::future::pending().await
            };
            Line::default().answer(far, handle).await
        });
        let called = call(near, Message::from(Vec::new()));
        let elapsed = tokio::time::timeout(Duration::from_millis(100), called).await;
        assert!(elapsed.is_err());
        assert!(dropped.await.is_err());
        assert_matches!(line.await, Ok(Ok(())));
    }

    #[tokio::test]
    async fn an_answer_that_is_cut_ends_with_an_error_that_may_be_retried() {
        let (answering, _unanswered) = endless();
        let (mut answer, line) = answered(Message::from(Vec::new()), async |_| Message {
            value: Vec::new(),
            streams: vec![answering],
        })
        .await;
        drop(line);
        let ended = answer.streams[0].next().await;
        assert_matches!(ended, Some(Err(schema::Error::Retry(_))));
    }

    #[tokio::test]
    async fn a_user_has_as_many_connections_as_one_may() {
        let line = Arc::new(Line::default());
        let open = |line: &Arc<Line>| -> (DuplexStream, _) {
            let (near, far) = tokio::io::duplex(BUFFER);
            let line = Arc::clone(line);
            let answering = async move { line.answer(far, async |message| message).await };
            (near, AbortOnDropHandle::new(tokio::spawn(answering)))
        };
        let mut held: Vec<_> = (0..CONNECTIONS).map(|_| open(&line)).collect();
        tokio::task::yield_now().await;
        let (near, refused) = open(&line);
        assert_matches!(refused.await, Ok(Err(Error::Limit { .. })));
        drop(near);
        drop(held.pop());
        tokio::task::yield_now().await;
        let (near, _answering) = open(&line);
        let answer = call(near, Message::from(b"once more".to_vec())).await;
        assert_eq!(answer.expect("an answer").value, b"once more");
    }
}
