//! `stream<u8>` over tokio's I/O: [`ReadProducer`] writes what an [`AsyncRead`] yields into a
//! stream a guest reads, and [`WriteConsumer`] writes what a guest writes into an [`AsyncWrite`],
//! which is dropped, and so closed, when the guest drops its end.

use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use wasmtime::StoreContextMut;
use wasmtime::component::{Destination, Source, StreamConsumer, StreamProducer, StreamResult};

/// The bytes a read into a host's buffer asks for.
const CAPACITY: usize = 64 * 1024;

/// A stream's producer that reads from `R` into the reader's buffer, ending at its end or its
/// first error.
pub struct ReadProducer<R>(pub Pin<Box<R>>);

impl<R> ReadProducer<R> {
    pub fn new(reader: R) -> Self {
        ReadProducer(Box::pin(reader))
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
        match self.0.as_mut().poll_read(cx, &mut buffer) {
            Poll::Ready(Ok(())) if buffer.filled().is_empty() => {
                Poll::Ready(Ok(StreamResult::Dropped))
            }
            Poll::Ready(Ok(())) => {
                let read = buffer.filled().len();
                destination.mark_written(read);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(_)) => Poll::Ready(Ok(StreamResult::Dropped)),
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
    pub fn new(writer: W) -> Self {
        WriteConsumer {
            writer: Box::pin(writer),
            flushing: false,
        }
    }
}

impl<W: AsyncWrite + Send + 'static> WriteConsumer<W> {
    fn poll_flush(&mut self, cx: &mut Context<'_>, finish: bool) -> Poll<wasmtime::Result<StreamResult>> {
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

/// Returns the exit status of `status` as a shell reports it: its code, or 128 and the signal
/// that ended it.
pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt as _;
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .expect("a process ends by a code or a signal")
}
