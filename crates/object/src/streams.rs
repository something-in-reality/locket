//! Adapters between tokio's I/O and content as `locket:blobstore` transfers it: a `stream<u8>`
//! and a `future<result<_, error>>` that reports how the stream ended.
//!
//! [`ReadProducer`] writes the bytes an [`AsyncRead`] yields into a stream that a guest reads,
//! and reports how it ended. [`Received`] forwards the value a guest writes into a future.
//! [`content`] returns a guest's bytes, which end only if its future reports that they are
//! complete. [`WriteConsumer`] writes a guest's bytes into an `AsyncWrite`.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::{Stream, StreamExt as _};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot;
use tokio_util::io::ReaderStream;
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Destination, FutureConsumer, Lift, Source, StreamConsumer, StreamProducer, StreamResult,
};

use crate::link::Refusal;

/// The maximum number of bytes in a read into a guest's buffer, a write from it, or a chunk of
/// content.
pub(crate) const CHUNK: usize = 64 * 1024;

/// How a stream ended: `ok`, or the reason it is incomplete.
pub(crate) type End = Result<(), Refusal>;

/// Returns the chunks that `reader` yields, which end if `ended` resolves `ok`, and a receiver
/// for the reason they are incomplete otherwise: a failed read, or a writer's future that
/// resolves `err` or is dropped. The chunks never yield an error. Once they are incomplete they
/// yield nothing more, and the caller drops the add that reads them, which aborts the store's
/// import.
pub(crate) fn content<R: AsyncRead + Send + 'static>(
    reader: R,
    ended: oneshot::Receiver<End>,
) -> (
    impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    oneshot::Receiver<String>,
) {
    let (incomplete, failed) = oneshot::channel();
    let chunks = ReaderStream::with_capacity(reader, CHUNK).map(|chunk| chunk.map_err(failure));
    let end = futures::stream::once(async move {
        let dropped = || Err("the value's future was dropped".to_owned());
        ended
            .await
            .map_or_else(|_| dropped(), |end| end.map_err(reason))
    });
    let end = end.filter_map(|end| std::future::ready(end.err().map(Err)));
    let items = chunks.chain(end).boxed();
    let content = futures::stream::unfold(
        (items, Some(incomplete)),
        |(mut items, incomplete)| async move {
            match items.next().await? {
                Ok(chunk) => Some((Ok(chunk), (items, incomplete))),
                Err(reason) => {
                    if let Some(incomplete) = incomplete {
                        drop(incomplete.send(reason));
                    }
                    std::future::pending().await
                }
            }
        },
    );
    (content, failed)
}

/// Returns the reason a read failed.
fn failure(error: io::Error) -> String {
    error.to_string()
}

/// Returns the reason a guest's value is incomplete, from the value its future resolved to.
fn reason(refusal: Refusal) -> String {
    match refusal {
        Refusal::Retry(reason) | Refusal::Reject(reason) => reason,
    }
}

/// A stream producer that reads from `R` into the reader's buffer until the end or the first
/// error, and then sends which of the two occurred.
pub(crate) struct ReadProducer<R> {
    reader: Pin<Box<R>>,
    end: Option<oneshot::Sender<End>>,
}

impl<R> ReadProducer<R> {
    /// Returns a producer of the bytes `reader` yields, and a receiver for how it ended.
    pub(crate) fn new(reader: R) -> (Self, oneshot::Receiver<End>) {
        let (end, ended) = oneshot::channel();
        let producer = ReadProducer {
            reader: Box::pin(reader),
            end: Some(end),
        };
        (producer, ended)
    }

    /// Sends how the stream ended, and drops it.
    fn end(&mut self, end: End) -> Poll<wasmtime::Result<StreamResult>> {
        if let Some(sender) = self.end.take() {
            drop(sender.send(end));
        }
        Poll::Ready(Ok(StreamResult::Dropped))
    }
}

impl<D, R: AsyncRead + Send + 'static> StreamProducer<D> for ReadProducer<R> {
    type Item = u8;
    type Buffer = Option<u8>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        destination: Destination<'a, u8, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        // A zero-length read asks for readiness, which `AsyncRead` cannot report, so report ready.
        if destination.remaining(&mut store)? == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut destination = destination.as_direct(store, CHUNK);
        let mut buffer = ReadBuf::new(destination.remaining()?);
        match self.reader.as_mut().poll_read(cx, &mut buffer) {
            Poll::Ready(Ok(())) if buffer.filled().is_empty() => self.end(Ok(())),
            Poll::Ready(Ok(())) => {
                let read = buffer.filled().len();
                destination.mark_written(read);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(error)) => self.end(Err(Refusal::Retry(error.to_string()))),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// A future consumer that forwards the value the guest writes.
pub(crate) struct Received<T>(Option<oneshot::Sender<T>>);

impl<T> Received<T> {
    /// Returns the consumer, and a receiver for the value written to it.
    pub(crate) fn new() -> (Self, oneshot::Receiver<T>) {
        let (sender, receiver) = oneshot::channel();
        (Received(Some(sender)), receiver)
    }
}

impl<T> Unpin for Received<T> {}

impl<D, T: Lift + Send + 'static> FutureConsumer<D> for Received<T> {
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

/// A stream consumer that writes the stream writer's bytes into `W`, flushing after each write.
/// `W` is dropped, and so closed, when the stream ends.
pub(crate) struct WriteConsumer<W> {
    writer: Pin<Box<W>>,
    flushing: bool,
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
    /// Flushes the bytes written so far. If the writer fails, the stream is dropped.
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
        // A zero-length write asks for readiness, which `AsyncWrite` cannot report, so report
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
