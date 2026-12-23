//! A stream or a future of a store as a `BoxStream` of bytes, and back.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::channel::mpsc;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _, stream};
use schema::Error;
use schema::kernel::Exit;
use tokio::sync::oneshot;
use wasmtime::component::{
    Destination, FutureAny, FutureConsumer, FutureReader, Lift, Lower, Source, StreamConsumer,
    StreamProducer, StreamReader, StreamResult, Val,
};
use wasmtime::{AsContextMut, StoreContextMut, bail};

/// The number of chunks a pipe buffers, besides the one each side has.
const DEPTH: usize = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A `stream<u8>`.
    Bytes,
    /// A `tuple<stream<u8>, future<result<_, error>>>`: the bytes, then the future's error if it
    /// has one.
    Contents,
    /// A `future<result<exit, error>>`: one chunk, the encoding of an [`Exit`], or the error.
    Exit,
}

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

fn resolved<T: Lift + Send + Sync + 'static>(
    mut store: impl AsContextMut,
    future: &FutureAny,
) -> wasmtime::Result<BoxFuture<'static, Result<T, Error>>> {
    let (sender, resolved) = oneshot::channel();
    let reader: FutureReader<Result<T, Error>> = future.clone().try_into_future_reader()?;
    reader.pipe(&mut store, End(Some(sender)))?;
    Ok(async move { resolved.await.unwrap_or_else(|_| Err(cut())) }.boxed())
}

fn cut() -> Error {
    Error::Retry("stream closed early".into())
}

pub(crate) fn into<S: AsContextMut>(
    mut store: S,
    mut pipe: BoxStream<'static, schema::Result<Bytes>>,
    kind: Kind,
) -> wasmtime::Result<Val> {
    if kind == Kind::Exit {
        let exit = async move {
            let exit = pipe.next().await.unwrap_or_else(|| Err(cut()))?;
            schema::decode::<Exit>(&exit).map_err(|_| cut())
        };
        return resolving(store, exit);
    }
    let (sender, ended) = oneshot::channel();
    let end = Some(sender);
    let stream = StreamReader::new(&mut store, Producer { pipe, end })?;
    let stream = Val::Stream(stream.try_into_stream_any(&mut store)?);
    if kind == Kind::Bytes {
        return Ok(stream);
    }
    let end = async move { ended.await.unwrap_or_else(|_| Err(cut())) };
    Ok(Val::Tuple(vec![stream, resolving(store, end)?]))
}

fn resolving<T: Lift + Lower + Send + Sync + 'static>(
    mut store: impl AsContextMut,
    value: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> wasmtime::Result<Val> {
    let value = FutureReader::new(&mut store, value.map(Ok::<_, wasmtime::Error>))?;
    Ok(Val::Future(value.try_into_future_any(&mut store)?))
}

struct Producer {
    pipe: BoxStream<'static, schema::Result<Bytes>>,
    end: Option<oneshot::Sender<Result<(), Error>>>,
}

impl<D> StreamProducer<D> for Producer {
    type Item = u8;
    type Buffer = Bytes;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _: StoreContextMut<'a, D>,
        mut destination: Destination<'a, u8, Bytes>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let ended = loop {
            match self.pipe.poll_next_unpin(cx) {
                // A read that completes with no bytes traps.
                Poll::Ready(Some(Ok(chunk))) if chunk.is_empty() => {}
                Poll::Ready(Some(Ok(chunk))) => {
                    destination.set_buffer(chunk);
                    return Poll::Ready(Ok(StreamResult::Completed));
                }
                Poll::Ready(Some(Err(error))) => break Err(error),
                Poll::Ready(None) => break Ok(()),
                Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
                Poll::Pending => return Poll::Pending,
            }
        };
        if let Some(end) = self.end.take() {
            drop(end.send(ended));
        }
        Poll::Ready(Ok(StreamResult::Dropped))
    }
}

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
