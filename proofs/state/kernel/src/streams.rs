//! Content as WASI 0.3 writes it, a `stream<u8>` and a `future<result<_, error>>` of how it
//! ended, over tokio's I/O: [`ReadProducer`] writes what an [`AsyncRead`] yields into a stream a
//! guest reads, and reports how it ended; [`WriteConsumer`] writes what a guest writes into an
//! [`AsyncWrite`], which is dropped, and so closed, when the guest drops its end; [`Received`]
//! hands on the value a guest writes into a future.

use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot;
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Destination, FutureConsumer, Lift, Source, StreamConsumer, StreamProducer, StreamResult,
};

/// The bytes a read into a guest's buffer, or a write from it, takes at most.
const CAPACITY: usize = 64 * 1024;

/// How a stream ended: `ok`, or why it is incomplete.
pub type End = Result<(), String>;

/// A stream's producer that reads from `R` into the reader's buffer until its end or its first
/// error, and sends which it was.
pub struct ReadProducer<R> {
    reader: Pin<Box<R>>,
    end: Option<oneshot::Sender<End>>,
}

impl<R> ReadProducer<R> {
    /// Returns the producer of what `reader` yields, and the receiver of how it ended.
    pub fn new(reader: R) -> (Self, oneshot::Receiver<End>) {
        let (end, ended) = oneshot::channel();
        let producer = ReadProducer {
            reader: Box::pin(reader),
            end: Some(end),
        };
        (producer, ended)
    }

    fn end(&mut self, end: End) -> Poll<wasmtime::Result<StreamResult>> {
        if let Some(sender) = self.end.take() {
            let _ = sender.send(end);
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
        // A zero-length read asks for readiness, which `AsyncRead` cannot report: it is ready.
        if destination.remaining(&mut store)? == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut destination = destination.as_direct(store, CAPACITY);
        let mut buffer = ReadBuf::new(destination.remaining()?);
        match self.reader.as_mut().poll_read(cx, &mut buffer) {
            Poll::Ready(Ok(())) if buffer.filled().is_empty() => self.end(Ok(())),
            Poll::Ready(Ok(())) => {
                let read = buffer.filled().len();
                destination.mark_written(read);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(error)) => self.end(Err(error.to_string())),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// A stream's consumer that writes into `W`, flushing after each write.
pub struct WriteConsumer<W> {
    writer: Pin<Box<W>>,
    flushing: bool,
}

impl<W> WriteConsumer<W> {
    /// Returns the consumer that writes into `writer`.
    pub fn new(writer: W) -> Self {
        WriteConsumer {
            writer: Box::pin(writer),
            flushing: false,
        }
    }
}

impl<W: AsyncWrite + Send + 'static> WriteConsumer<W> {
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
        store: StoreContextMut<D>,
        source: Source<u8>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if self.flushing {
            return self.poll_flush(cx, finish);
        }
        let mut source = source.as_direct(store);
        let bytes = source.remaining()?;
        // A zero-length write asks for readiness, which `AsyncWrite` cannot report: it is ready.
        if bytes.is_empty() {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        match self.writer.as_mut().poll_write(cx, bytes) {
            Poll::Ready(Ok(0)) | Poll::Ready(Err(_)) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Ready(Ok(written)) => {
                source.mark_read(written);
                self.poll_flush(cx, finish)
            }
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// A future's consumer that sends on the value the guest writes.
pub struct Received<T>(Option<oneshot::Sender<T>>);

impl<T> Received<T> {
    /// Returns the consumer, and the receiver of the value it is written.
    pub fn new() -> (Self, oneshot::Receiver<T>) {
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
        mut store: StoreContextMut<D>,
        mut source: Source<'_, T>,
        _: bool,
    ) -> Poll<wasmtime::Result<()>> {
        let mut value = None;
        source.read(&mut store, &mut value)?;
        if let (Some(value), Some(sender)) = (value, self.0.take()) {
            let _ = sender.send(value);
        }
        Poll::Ready(Ok(()))
    }
}
