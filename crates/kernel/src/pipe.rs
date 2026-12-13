//! Conversions between a store's `stream<u8>`, with the `future<result<_, error>>` of how it
//! ended, and a `BoxStream`, in both directions; and a `stream<u8>` written into tokio's
//! [`AsyncWrite`] ([`WriteConsumer`]).
//!
//! `out_of` passes a stream's bytes to a consumer that sends them on a bounded channel, and the
//! future's value to an end consumer. The resulting pipe yields the bytes until the stream ends,
//! then the end. `into` creates a stream whose producer writes the pipe's bytes, and a future
//! that resolves to how the pipe ended once the stream has ended.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::channel::mpsc;
use futures::{StreamExt as _, stream};
use schema::Error;
use tokio::io::AsyncWrite;
use tokio::sync::oneshot;
use wasmtime::component::{
    Destination, FutureAny, FutureConsumer, FutureReader, Source, StreamAny, StreamConsumer,
    StreamProducer, StreamReader, StreamResult,
};
use wasmtime::{AsContextMut, StoreContextMut};

use crate::bindings::component::types::Error as Failed;
use futures::stream::BoxStream;

/// The maximum number of bytes in one write into a store.
pub(crate) const CAPACITY: usize = 64 * 1024;

/// The number of chunks a pipe buffers in flight, in addition to the one each side has.
const DEPTH: usize = 1;

/// The value of a stream's end, as represented in a store.
type Ended = Result<(), Failed>;

/// Returns the bytes of `stream`, a `stream<u8>` of `store`. The result ends as `end` resolves if
/// `end` is given, and cleanly otherwise.
///
/// # Errors
///
/// Returns an error if `stream` is not a `stream<u8>` of `store`, or `end` is not a
/// `future<result<_, error>>` of `store`.
pub(crate) fn out_of<S: AsContextMut>(
    mut store: S,
    stream: StreamAny,
    end: Option<FutureAny>,
) -> wasmtime::Result<BoxStream<'static, schema::Result<Bytes>>> {
    let reader = stream.try_into_stream_reader::<u8>()?;
    let (sender, chunks) = mpsc::channel(DEPTH);
    reader.pipe(&mut store, Consumer(sender))?;
    let ended = match end {
        Some(end) => {
            let (sender, ended) = oneshot::channel();
            let end: FutureReader<Ended> = end.try_into_future_reader()?;
            end.pipe(&mut store, End(Some(sender)))?;
            Some(ended)
        }
        None => None,
    };
    let last = stream::once(async move {
        match ended?.await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(Err(error.into())),
            Err(_) => Some(Err(Error::Retry("stream closed early".into()))),
        }
    });
    Ok(Box::pin(
        chunks.map(Ok).chain(last.filter_map(std::future::ready)),
    ))
}

/// Returns a `stream<u8>` of `store` that yields `pipe`'s bytes and, if `ended` is true, the
/// `future<result<_, error>>` of how the pipe ended.
///
/// # Errors
///
/// Returns an error if the store has no room for more streams or futures.
pub(crate) fn into<S: AsContextMut>(
    mut store: S,
    pipe: BoxStream<'static, schema::Result<Bytes>>,
    ended: bool,
) -> wasmtime::Result<(StreamAny, Option<FutureAny>)> {
    let (sender, end) = oneshot::channel();
    let producer = Producer {
        pipe,
        held: Bytes::new(),
        end: Some(sender),
    };
    let stream = StreamReader::new(&mut store, producer)?.try_into_stream_any(&mut store)?;
    if !ended {
        return Ok((stream, None));
    }
    let end = async move {
        let unread = "the stream was dropped before its end";
        let ended = end
            .await
            .unwrap_or_else(|_| Err(Failed::Retry(unread.into())));
        Ok::<Ended, wasmtime::Error>(ended)
    };
    let end = FutureReader::new(&mut store, end)?.try_into_future_any(&mut store)?;
    Ok((stream, Some(end)))
}

/// A stream producer that writes a pipe's bytes into the reader's buffer and, when the pipe
/// ends, sends how it ended.
struct Producer {
    pipe: BoxStream<'static, schema::Result<Bytes>>,
    /// The pipe's bytes that have not been written yet.
    held: Bytes,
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
        if self.held.is_empty() {
            match self.pipe.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(chunk))) => self.held = chunk,
                Poll::Ready(Some(Err(error))) => return self.end(Err(error.into())),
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
        let written = room.len().min(self.held.len());
        room[..written].copy_from_slice(&self.held[..written]);
        destination.mark_written(written);
        let rest = self.held.split_off(written);
        self.held = rest;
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

/// A future consumer that sends the end value the writer writes.
struct End(Option<oneshot::Sender<Ended>>);

impl<D> FutureConsumer<D> for End {
    type Item = Ended;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        mut store: StoreContextMut<'_, D>,
        mut source: Source<'_, Ended>,
        _: bool,
    ) -> Poll<wasmtime::Result<()>> {
        let mut ended = None;
        source.read(&mut store, &mut ended)?;
        if let (Some(ended), Some(sender)) = (ended, self.0.take()) {
            drop(sender.send(ended));
        }
        Poll::Ready(Ok(()))
    }
}

/// A stream consumer that writes the stream's bytes into `W`, flushing after each write. The
/// writer is dropped, and therefore closed, once the stream ends.
pub(crate) struct WriteConsumer<W> {
    writer: Pin<Box<W>>,
    flushing: bool,
}

impl<W> std::fmt::Debug for WriteConsumer<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteConsumer")
            .field("flushing", &self.flushing)
            .finish_non_exhaustive()
    }
}

impl<W> WriteConsumer<W> {
    /// Returns a consumer that writes into `writer`.
    pub(crate) fn new(writer: W) -> Self {
        WriteConsumer {
            writer: Box::pin(writer),
            flushing: false,
        }
    }
}

impl<W: AsyncWrite + Send + 'static> WriteConsumer<W> {
    /// Flushes the written bytes. If the writer fails, the stream is dropped.
    fn poll_flush(
        &mut self,
        cx: &mut Context<'_>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        match self.writer.as_mut().poll_flush(cx) {
            Poll::Ready(Ok(())) => {
                self.flushing = false;
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(_)) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => {
                self.flushing = false;
                Poll::Ready(Ok(StreamResult::Cancelled))
            }
            Poll::Pending => {
                self.flushing = true;
                Poll::Pending
            }
        }
    }
}

impl<D, W: AsyncWrite + Send + 'static> StreamConsumer<D> for WriteConsumer<W> {
    type Item = u8;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        store: StoreContextMut<'_, D>,
        source: Source<'_, u8>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if self.flushing {
            return self.poll_flush(cx, finish);
        }
        let mut source = source.as_direct(store);
        let bytes = source.remaining()?;
        // A zero-length write checks for readiness, which `AsyncWrite` cannot report, so report
        // ready.
        if bytes.is_empty() {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        match self.writer.as_mut().poll_write(cx, bytes) {
            Poll::Ready(Ok(0) | Err(_)) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Ready(Ok(written)) => {
                source.mark_read(written);
                self.poll_flush(cx, finish)
            }
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}
