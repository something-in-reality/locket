//! A connection that ends once idle, the copying of one both ways, a deadline, and the count of those
//! served at once.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Copies `one` to `other` and `other` to `one` until both have ended.
pub(crate) async fn splice<A, B>(mut one: A, mut other: B) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    tokio::io::copy_bidirectional(&mut one, &mut other).await?;
    Ok(())
}

/// A connection that fails with [`io::ErrorKind::TimedOut`] once it has read and written nothing for
/// `idle`.
pub(crate) struct Idle<T> {
    io: T,
    idle: Duration,
    /// When the connection last read or wrote.
    last: Instant,
    /// Ends no earlier than `idle` after `last`.
    timer: Pin<Box<dyn Future<Output = ()>>>,
}

impl<T> Idle<T> {
    pub(crate) fn new(io: T, idle: Duration) -> Idle<T> {
        Idle {
            io,
            idle,
            last: Instant::now(),
            timer: Box::pin(locket::sleep(idle)),
        }
    }

    /// Returns whether the connection is idle, and otherwise has `cx` woken when it may be.
    fn expired(&mut self, cx: &mut Context<'_>) -> bool {
        while self.timer.as_mut().poll(cx).is_ready() {
            let since = self.last.elapsed();
            if since >= self.idle {
                return true;
            }
            self.timer = Box::pin(locket::sleep(self.idle - since));
        }
        false
    }

    /// Returns the result of a pending use of the connection.
    fn pending<R>(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<R>> {
        if self.expired(cx) {
            Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
        } else {
            Poll::Pending
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Idle<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match Pin::new(&mut this.io).poll_read(cx, buf) {
            Poll::Ready(read) => {
                this.last = Instant::now();
                Poll::Ready(read)
            }
            Poll::Pending => this.pending(cx),
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Idle<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match Pin::new(&mut this.io).poll_write(cx, data) {
            Poll::Ready(written) => {
                this.last = Instant::now();
                Poll::Ready(written)
            }
            Poll::Pending => this.pending(cx),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match Pin::new(&mut this.io).poll_flush(cx) {
            Poll::Pending => this.pending(cx),
            flushed => flushed,
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

/// Returns the output of `future`, or `None` if it takes longer than `longest`.
pub(crate) async fn within<F: Future>(longest: Duration, future: F) -> Option<F::Output> {
    let raced = futures::future::select(Box::pin(future), Box::pin(locket::sleep(longest)));
    match raced.await {
        futures::future::Either::Left((output, _)) => Some(output),
        futures::future::Either::Right(((), _)) => None,
    }
}

/// The most connections of one [`Count`] that are served at once.
pub(crate) const MOST: usize = 1024;

pub(crate) struct Count(AtomicUsize);

/// The connections from the internet, accepted on a public port or carried here by another host's proxy.
pub(crate) static PUBLIC: Count = Count(AtomicUsize::new(0));

/// The connections to the loopback port, which clients on the internet cannot use up.
pub(crate) static OWN: Count = Count(AtomicUsize::new(0));

/// One connection of a [`Count`], counted while it lives.
pub(crate) struct Counted(&'static Count);

impl Count {
    /// Counts one more connection, or returns `None` if [`MOST`] are open.
    pub(crate) fn one(&'static self) -> Option<Counted> {
        let counted = (self.0).try_update(Ordering::SeqCst, Ordering::SeqCst, |open| {
            (open < MOST).then_some(open + 1)
        });
        counted.ok().map(|_| Counted(self))
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::SeqCst);
    }
}
