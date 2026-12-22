//! A connection that ends once idle, the copying of a connection both ways, a deadline, and the
//! count of the connections the edge serves at once.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Copies `one` to `other` and `other` to `one` until both have ended, ending each side's
/// writing when the other side's reading ends.
///
/// # Errors
///
/// Returns the first error of either side.
pub(crate) async fn splice<A, B>(mut one: A, mut other: B) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    tokio::io::copy_bidirectional(&mut one, &mut other).await?;
    Ok(())
}

/// A connection that fails with [`io::ErrorKind::TimedOut`] once it has read and written nothing
/// for its idle time.
pub(crate) struct Idle<T> {
    io: T,
    idle: Duration,
    /// When the connection last read or wrote.
    last: Instant,
    /// The wait that ends no earlier than `idle` after `last`.
    timer: Pin<Box<dyn Future<Output = ()>>>,
}

impl<T> Idle<T> {
    /// Returns `io`, which fails once idle for `idle`.
    pub(crate) fn new(io: T, idle: Duration) -> Idle<T> {
        Idle {
            io,
            idle,
            last: Instant::now(),
            timer: Box::pin(locket::sleep(idle)),
        }
    }

    /// Returns whether the connection has been idle for its idle time, and otherwise arranges for
    /// `cx` to be woken when it may have been.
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

    /// Returns the result of a pending use of the connection: `TimedOut` once it is idle.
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

/// The most connections of one [`Count`] the edge serves at once.
pub(crate) const MOST: usize = 1024;

/// A count of connections the edge serves at once.
pub(crate) struct Count(AtomicUsize);

/// The connections from the internet: those the edge accepts on a public port, and those another
/// host's edge carries here to a port of this host or to the ACME responder.
pub(crate) static PUBLIC: Count = Count(AtomicUsize::new(0));

/// The connections from the locket's hosts, which clients on the internet cannot use up: those the
/// edge accepts on a loopback port, and those another host's edge carries here to reach the
/// internet.
pub(crate) static OWN: Count = Count(AtomicUsize::new(0));

/// One of the connections of a [`Count`], counted while it lives.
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
