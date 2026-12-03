//! A body bounded in size and in the wait between its frames.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use tokio::time::{Instant, Sleep};
use wasmtime_wasi_http::Error;

use crate::{BODY, IDLE};

/// Which way a body travels, which decides its bound and its errors.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Side {
    /// A request's body, to an app: at most [`BODY`] bytes.
    Request,
    /// A response's body, from an app: unbounded in size.
    Response,
}

impl Side {
    /// Returns the most bytes a body of this side carries.
    fn limit(self) -> u64 {
        match self {
            Side::Request => BODY,
            Side::Response => u64::MAX,
        }
    }

    /// Returns the error of a body that waited [`IDLE`] for a frame.
    fn idle(self) -> Error {
        match self {
            Side::Request => Error::ConnectionReadTimeout,
            Side::Response => Error::HttpResponseTimeout,
        }
    }

    /// Returns the error of a body past [`Side::limit`].
    fn exceeded(self) -> Error {
        match self {
            Side::Request => Error::HttpRequestBodySize(Some(BODY)),
            Side::Response => Error::HttpResponseBodySize(None),
        }
    }
}

pin_project_lite::pin_project! {
    /// A body that fails once it passes its side's limit, or waits [`IDLE`] for a frame.
    #[derive(Debug)]
    pub(crate) struct Bounded<B> {
        #[pin]
        body: B,
        #[pin]
        idle: Sleep,
        remaining: u64,
        side: Side,
    }
}

impl<B> Bounded<B> {
    /// Bounds `body` as a body of `side`; the wait for its first frame starts now.
    pub(crate) fn new(side: Side, body: B) -> Bounded<B> {
        Bounded {
            body,
            idle: tokio::time::sleep(IDLE),
            remaining: side.limit(),
            side,
        }
    }
}

impl<B: Body<Data = Bytes, Error = Error>> Body for Bounded<B> {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        let this = self.project();
        match this.body.poll_frame(cx) {
            Poll::Pending => this.idle.poll(cx).map(|()| Some(Err(this.side.idle()))),
            Poll::Ready(Some(Ok(frame))) => {
                let length = frame.data_ref().map_or(0, Bytes::len) as u64;
                let Some(remaining) = this.remaining.checked_sub(length) else {
                    return Poll::Ready(Some(Err(this.side.exceeded())));
                };
                *this.remaining = remaining;
                this.idle.reset(Instant::now() + IDLE);
                Poll::Ready(Some(Ok(frame)))
            }
            done => done,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use http_body_util::{BodyExt as _, Full};

    use super::*;

    /// A body that never yields a frame.
    struct Stalled;

    impl Body for Stalled {
        type Data = Bytes;
        type Error = Error;

        fn poll_frame(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
            Poll::Pending
        }
    }

    // A request body past `BODY` bytes fails, as does one that waits `IDLE` for a frame.
    #[tokio::test(start_paused = true)]
    async fn bounds_size_and_wait() {
        let large = Full::new(Bytes::from(vec![0; BODY as usize + 1])).map_err(Error::from);
        let refused = Bounded::new(Side::Request, large).collect().await;
        assert!(matches!(
            refused,
            Err(Error::HttpRequestBodySize(Some(BODY)))
        ));

        let stalled = Bounded::new(Side::Request, Stalled).collect().await;
        assert!(matches!(stalled, Err(Error::ConnectionReadTimeout)));
    }
}
