//! `stream<u8>` from tokio's I/O: [`ReadProducer`] writes what an [`AsyncRead`] yields into a
//! stream a guest reads.

use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, ReadBuf};
use wasmtime::StoreContextMut;
use wasmtime::component::{Destination, StreamProducer, StreamResult};

/// The bytes a read into a guest's buffer asks for.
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
