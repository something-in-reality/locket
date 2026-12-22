//! Conversions between the values of a store that are carried as streams ([`Kind`]) and a
//! `BoxStream`, in both directions.
//!
//! `out_of` passes a stream's bytes to a consumer that sends them on a bounded channel, and a
//! future's value to a consumer of its own. The resulting pipe yields the bytes until the stream
//! ends, then the end. `into` creates a stream whose producer writes the pipe's bytes, and a future
//! that resolves to how the pipe ended once the stream has ended.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::channel::mpsc;
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _, stream};
use schema::Error;
use schema::kernel::Exit;
use tokio::sync::oneshot;
use wasmtime::component::{
    Destination, FutureAny, FutureConsumer, FutureReader, Lift, Source, StreamConsumer,
    StreamProducer, StreamReader, StreamResult, Val,
};
use wasmtime::{AsContextMut, StoreContextMut, bail};

use futures::stream::BoxStream;

/// The maximum number of bytes in one write into a store.
pub(crate) const CAPACITY: usize = 64 * 1024;

/// The number of chunks a pipe buffers in flight, in addition to the one each side has.
const DEPTH: usize = 1;

/// The value of a stream's end, as represented in a store.
type Ended = Result<(), Error>;

/// What a value that is carried as a stream is, by its type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A `stream<u8>`: its bytes.
    Bytes,
    /// A `tuple<stream<u8>, future<result<_, error>>>`: the stream's bytes, then the future's error if
    /// it has one.
    Contents,
    /// A `future<result<exit, error>>`: one chunk, the encoding of an [`Exit`], or the error.
    Exit,
}

/// Returns `value`, of `store` and of `kind`, as a stream.
///
/// # Errors
///
/// Returns an error if `value` is not of `store`, or not of `kind`.
pub(crate) fn out_of<S: AsContextMut>(
    mut store: S,
    kind: Kind,
    value: &Val,
) -> wasmtime::Result<BoxStream<'static, schema::Result<Bytes>>> {
    let (stream, end) = match (kind, value) {
        (Kind::Bytes, Val::Stream(stream)) => (stream, None),
        (Kind::Contents, Val::Tuple(values)) => match values.as_slice() {
            [Val::Stream(stream), Val::Future(end)] => (stream, Some(end)),
            _ => bail!("expected a stream and its end"),
        },
        (Kind::Exit, Val::Future(exit)) => {
            let exit = resolved::<Exit>(&mut store, exit)?;
            let exit = async move { Ok(Bytes::from(schema::encode(&exit.await?))) };
            return Ok(stream::once(exit).boxed());
        }
        _ => bail!("expected a stream of the kind {kind:?}"),
    };
    let reader = stream.clone().try_into_stream_reader::<u8>()?;
    let (sender, chunks) = mpsc::channel(DEPTH);
    reader.pipe(&mut store, Consumer(sender))?;
    let ended = end.map(|end| resolved::<()>(&mut store, end)).transpose()?;
    let last = stream::once(async move { ended?.await.err().map(Err) });
    let last = last.filter_map(std::future::ready);
    Ok(chunks.map(Ok).chain(last).boxed())
}

/// Returns the value of `future`, a `future<result<T, error>>` of `store`, once it has one.
///
/// # Errors
///
/// Returns an error if `future` is not of `store`, or of another type.
fn resolved<T: Lift + Send + Sync + 'static>(
    mut store: impl AsContextMut,
    future: &FutureAny,
) -> wasmtime::Result<BoxFuture<'static, Result<T, Error>>> {
    let (sender, resolved) = oneshot::channel();
    let reader: FutureReader<Result<T, Error>> = future.clone().try_into_future_reader()?;
    reader.pipe(&mut store, End(Some(sender)))?;
    Ok(async move { resolved.await.unwrap_or_else(|_| Err(cut())) }.boxed())
}

/// Returns the error of a stream that is dropped before its end.
fn cut() -> Error {
    Error::Retry("stream closed early".into())
}

/// Returns `pipe` as a value of `store` of `kind`.
///
/// # Errors
///
/// Returns an error if the store has no room for more streams or futures.
pub(crate) fn into<S: AsContextMut>(
    mut store: S,
    mut pipe: BoxStream<'static, schema::Result<Bytes>>,
    kind: Kind,
) -> wasmtime::Result<Val> {
    if kind == Kind::Exit {
        let exit = async move {
            let exit = pipe.next().await.unwrap_or_else(|| Err(cut()));
            let read = |exit: Bytes| schema::decode(&exit).map_err(|_| cut());
            Ok::<Result<Exit, Error>, wasmtime::Error>(exit.and_then(read))
        };
        let exit = FutureReader::new(&mut store, exit)?;
        return Ok(Val::Future(exit.try_into_future_any(&mut store)?));
    }
    let (sender, end) = oneshot::channel();
    let producer = Producer {
        pipe,
        unwritten: Bytes::new(),
        end: Some(sender),
    };
    let stream = StreamReader::new(&mut store, producer)?.try_into_stream_any(&mut store)?;
    let stream = Val::Stream(stream);
    if kind == Kind::Bytes {
        return Ok(stream);
    }
    let end = async move {
        let unread = "the stream was dropped before its end";
        let ended = end
            .await
            .unwrap_or_else(|_| Err(Error::Retry(unread.into())));
        Ok::<Ended, wasmtime::Error>(ended)
    };
    let end = FutureReader::new(&mut store, end)?.try_into_future_any(&mut store)?;
    Ok(Val::Tuple(vec![stream, Val::Future(end)]))
}

/// A stream producer that writes a pipe's bytes into the reader's buffer and, when the pipe
/// ends, sends how it ended.
struct Producer {
    pipe: BoxStream<'static, schema::Result<Bytes>>,
    /// The pipe's bytes that have not been written yet.
    unwritten: Bytes,
    end: Option<oneshot::Sender<Ended>>,
}

impl Producer {
    /// Sends `ended` and ends the stream.
    fn end(&mut self, ended: Ended) -> Poll<wasmtime::Result<StreamResult>> {
        if let Some(end) = self.end.take() {
            drop(end.send(ended));
        }
        Poll::Ready(Ok(StreamResult::Dropped))
    }
}

impl<D> StreamProducer<D> for Producer {
    type Item = u8;
    type Buffer = Option<u8>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        destination: Destination<'a, u8, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if self.unwritten.is_empty() {
            match self.pipe.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(chunk))) => self.unwritten = chunk,
                Poll::Ready(Some(Err(error))) => return self.end(Err(error)),
                Poll::Ready(None) => return self.end(Ok(())),
                Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
                Poll::Pending => return Poll::Pending,
            }
        }
        // A zero-length read checks for readiness, and bytes are available.
        if destination.remaining(&mut store)? == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut destination = destination.as_direct(store, CAPACITY);
        let room = destination.remaining()?;
        let written = room.len().min(self.unwritten.len());
        room[..written].copy_from_slice(&self.unwritten[..written]);
        destination.mark_written(written);
        let rest = self.unwritten.split_off(written);
        self.unwritten = rest;
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

/// A stream consumer that sends the writer's bytes on a bounded channel. The channel ends once
/// the writer drops its end.
struct Consumer(mpsc::Sender<Bytes>);

impl<D> StreamConsumer<D> for Consumer {
    type Item = u8;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        store: StoreContextMut<'_, D>,
        source: Source<'_, u8>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        match self.0.poll_ready(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(_)) => return Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => return Poll::Pending,
        }
        let mut source = source.as_direct(store);
        let bytes = source.remaining()?;
        // A zero-length write checks for readiness, and the channel has room.
        if bytes.is_empty() {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let chunk = Bytes::copy_from_slice(bytes);
        let read = chunk.len();
        if self.0.start_send(chunk).is_err() {
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        source.mark_read(read);
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

/// A future consumer that sends the value the writer writes.
struct End<T>(Option<oneshot::Sender<T>>);

impl<D, T: Lift + Send + Sync + 'static> FutureConsumer<D> for End<T> {
    type Item = T;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        mut store: StoreContextMut<'_, D>,
        mut source: Source<'_, T>,
        _: bool,
    ) -> Poll<wasmtime::Result<()>> {
        let mut value = None;
        source.read(&mut store, &mut value)?;
        if let (Some(value), Some(sender)) = (value, self.0.take()) {
            drop(sender.send(value));
        }
        Poll::Ready(Ok(()))
    }
}
