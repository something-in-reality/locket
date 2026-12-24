//! A stream of a store as the body of a message, and back.

use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::channel::mpsc;
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _, stream};
use net::Body;
use schema::Error;
use schema::programs::Output;
use tokio::sync::oneshot;
use wasmtime::component::{
    ComponentType, Destination, FutureAny, FutureConsumer, FutureReader, Lift, Lower, ReadBuffer,
    Source, StreamAny, StreamConsumer, StreamProducer, StreamReader, StreamResult, Val,
    WriteBuffer,
};
use wasmtime::{AsContextMut, StoreContextMut, bail};

/// The number of chunks a pipe buffers, besides the one each side has.
const DEPTH: usize = 1;

/// The most bytes of a `stream<u8>` in one chunk.
const CHUNK: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A `stream<u8>`.
    Bytes,
    /// A `stream<output>`: one item in each chunk.
    Output,
    /// A `tuple<stream<u8>, future<result<_, error>>>`: the bytes, then the future's error if it
    /// has one.
    Contents,
}

/// An item of a stream, and how a chunk of a body holds items.
trait Item: ComponentType + Lift + Lower + Send + Sync + Unpin + 'static {
    type Read: ReadBuffer<Self>;
    type Written: WriteBuffer<Self> + Default;

    /// Returns a buffer for the next chunk, where `waiting` items can be read.
    fn buffer(waiting: usize) -> Self::Read;

    fn chunk(read: Self::Read) -> Bytes;

    fn items(chunk: Bytes) -> Result<Self::Written, Error>;
}

impl Item for u8 {
    type Read = Vec<u8>;
    type Written = Bytes;

    fn buffer(waiting: usize) -> Vec<u8> {
        Vec::with_capacity(waiting.min(CHUNK))
    }

    fn chunk(read: Vec<u8>) -> Bytes {
        read.into()
    }

    fn items(chunk: Bytes) -> Result<Bytes, Error> {
        Ok(chunk)
    }
}

impl Item for Output {
    type Read = Option<Output>;
    type Written = Option<Output>;

    fn buffer(_: usize) -> Option<Output> {
        None
    }

    fn chunk(read: Option<Output>) -> Bytes {
        read.map_or_else(Bytes::new, |output| schema::encode(&output).into())
    }

    fn items(chunk: Bytes) -> Result<Option<Output>, Error> {
        Ok(Some(schema::decode(&chunk)?))
    }
}

pub(crate) fn out_of<S: AsContextMut>(
    mut store: S,
    kind: Kind,
    value: &Val,
) -> wasmtime::Result<Body> {
    let (stream, end) = match (kind, value) {
        (Kind::Bytes, Val::Stream(stream)) => (stream, None),
        (Kind::Output, Val::Stream(stream)) => return chunks::<Output>(store, stream),
        (Kind::Contents, Val::Tuple(values)) => match values.as_slice() {
            [Val::Stream(stream), Val::Future(end)] => (stream, Some(end)),
            _ => bail!("expected a stream and its end"),
        },
        _ => bail!("expected a stream of the kind {kind:?}"),
    };
    let chunks = chunks::<u8>(&mut store, stream)?;
    let ended = end.map(|end| resolved(&mut store, end)).transpose()?;
    let last = stream::once(async move { ended?.await.err().map(Err) });
    let last = last.filter_map(std::future::ready);
    Ok(chunks.chain(last).boxed())
}

fn chunks<T: Item>(mut store: impl AsContextMut, stream: &StreamAny) -> wasmtime::Result<Body> {
    let reader = stream.clone().try_into_stream_reader::<T>()?;
    let (sender, chunks) = mpsc::channel(DEPTH);
    reader.pipe(&mut store, Consumer(sender, PhantomData::<T>))?;
    Ok(chunks.map(Ok).boxed())
}

fn resolved(
    mut store: impl AsContextMut,
    future: &FutureAny,
) -> wasmtime::Result<BoxFuture<'static, Result<(), Error>>> {
    let (sender, resolved) = oneshot::channel();
    let reader: FutureReader<Result<(), Error>> = future.clone().try_into_future_reader()?;
    reader.pipe(&mut store, End(Some(sender)))?;
    Ok(async move { resolved.await.unwrap_or_else(|_| Err(cut())) }.boxed())
}

fn cut() -> Error {
    Error::Retry("stream closed early".into())
}

pub(crate) fn into<S: AsContextMut>(mut store: S, body: Body, kind: Kind) -> wasmtime::Result<Val> {
    let (sender, ended) = oneshot::channel();
    let end = Some(sender);
    match kind {
        Kind::Output => written::<Output>(store, body, end),
        Kind::Bytes => written::<u8>(store, body, end),
        Kind::Contents => {
            let stream = written::<u8>(&mut store, body, end)?;
            let ended =
                async move { Ok::<_, wasmtime::Error>(ended.await.unwrap_or_else(|_| Err(cut()))) };
            let ended = FutureReader::new(&mut store, ended)?.try_into_future_any(&mut store)?;
            Ok(Val::Tuple(vec![stream, Val::Future(ended)]))
        }
    }
}

fn written<T: Item>(
    mut store: impl AsContextMut,
    body: Body,
    end: Option<oneshot::Sender<Result<(), Error>>>,
) -> wasmtime::Result<Val> {
    let item = PhantomData::<T>;
    let stream = StreamReader::new(&mut store, Producer { body, end, item })?;
    Ok(Val::Stream(stream.try_into_stream_any(&mut store)?))
}

struct Producer<T> {
    body: Body,
    end: Option<oneshot::Sender<Result<(), Error>>>,
    item: PhantomData<T>,
}

impl<D, T: Item> StreamProducer<D> for Producer<T> {
    type Item = T;
    type Buffer = T::Written;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _: StoreContextMut<'a, D>,
        mut destination: Destination<'a, T, T::Written>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let ended = loop {
            let chunk = match self.body.poll_next_unpin(cx) {
                Poll::Ready(Some(chunk)) => chunk,
                Poll::Ready(None) => break Ok(()),
                Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
                Poll::Pending => return Poll::Pending,
            };
            match chunk {
                // A read that completes with no items traps.
                Ok(chunk) if chunk.is_empty() => {}
                Ok(chunk) => match T::items(chunk) {
                    Ok(items) => {
                        destination.set_buffer(items);
                        return Poll::Ready(Ok(StreamResult::Completed));
                    }
                    Err(error) => break Err(error),
                },
                Err(error) => break Err(error),
            }
        };
        if let Some(end) = self.end.take() {
            drop(end.send(ended));
        }
        Poll::Ready(Ok(StreamResult::Dropped))
    }
}

struct Consumer<T>(mpsc::Sender<Bytes>, PhantomData<T>);

impl<D, T: Item> StreamConsumer<D> for Consumer<T> {
    type Item = T;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'_, D>,
        mut source: Source<'_, T>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        match self.0.poll_ready(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(_)) => return Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => return Poll::Pending,
        }
        let waiting = source.remaining(&mut store)?;
        // A zero-length write checks for readiness, and the channel has room.
        if waiting == 0 {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut read = T::buffer(waiting);
        source.read(&mut store, &mut read)?;
        if self.0.start_send(T::chunk(read)).is_err() {
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

struct End(Option<oneshot::Sender<Result<(), Error>>>);

impl<D> FutureConsumer<D> for End {
    type Item = Result<(), Error>;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        mut store: StoreContextMut<'_, D>,
        mut source: Source<'_, Result<(), Error>>,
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
