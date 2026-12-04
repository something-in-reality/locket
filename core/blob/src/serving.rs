//! [`Serving`], the requests a store serves, admitted while it is open.

use std::time::Duration;

use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler as _};
use iroh_blobs::BlobsProtocol;
use iroh_blobs::api::TempTag;
use iroh_blobs::provider::events::{
    AbortReason, EventMask, EventSender, ObserveMode, ProviderMessage, RequestMode, RequestUpdate,
};
use irpc::channel::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// The store's event mask: iroh-blobs' defaults, which refuse a push, with every get, get-many
/// and observe request put to [`Serving`] to admit and track. Observe requests are those
/// [`Store::await_completion`](crate::Store::await_completion) makes of a peer.
const EVENTS: EventMask = EventMask {
    get: RequestMode::Intercept,
    get_many: RequestMode::Intercept,
    observe: ObserveMode::Intercept,
    ..EventMask::DEFAULT
};

/// The requests a store serves.
///
/// iroh-blobs serves each request on a task of its own, reading the store until the request
/// ends, once the request is admitted. A request is admitted while the store is open and tracked
/// until it ends; [`close`] refuses new ones, closes every connection being served, and returns
/// once each admitted request has ended, so the store then closes under no reader. It also holds
/// the blobs held unnamed ([`Serving::hold`]) until their bound or the close.
///
/// [`close`]: Serving::close
#[derive(Debug, Clone)]
pub(crate) struct Serving {
    /// The task that admits requests, and each request until it ends.
    requests: TaskTracker,
    /// Cancelled by [`Serving::close`], ending the admitting task and every [`Serving::accept`].
    closed: CancellationToken,
}

impl Serving {
    /// Returns the protocol serving `blobs`, with each request put to a new `Serving`.
    pub(crate) fn protocol(blobs: &iroh_blobs::api::Store) -> (BlobsProtocol, Serving) {
        let (events, mut messages) = EventSender::channel(32, EVENTS);
        let serving = Serving {
            requests: TaskTracker::new(),
            closed: CancellationToken::new(),
        };
        let admitting = serving.clone();
        // Ends when the protocol, which holds the sender, is dropped, or once closed: iroh-blobs
        // then refuses every request, its answer's sender dropped with the receiver.
        serving.requests.spawn(async move {
            loop {
                let message = tokio::select! {
                    biased;
                    () = admitting.closed.cancelled() => return,
                    message = messages.recv() => message,
                };
                match message {
                    None => return,
                    Some(ProviderMessage::GetRequestReceived(request)) => {
                        admitting.admit(request.tx, request.rx);
                    }
                    Some(ProviderMessage::GetManyRequestReceived(request)) => {
                        admitting.admit(request.tx, request.rx);
                    }
                    Some(ProviderMessage::ObserveRequestReceived(request)) => {
                        admitting.admit(request.tx, request.rx);
                    }
                    // EVENTS asks for no other message.
                    Some(_) => {}
                }
            }
        });
        (BlobsProtocol::new(blobs, Some(events)), serving)
    }

    /// Admits a request, tracking it until `updates` ends, which it does as the request ends.
    fn admit(
        &self,
        answer: oneshot::Sender<Result<(), AbortReason>>,
        mut updates: mpsc::Receiver<RequestUpdate>,
    ) {
        self.requests.spawn(async move {
            // A requester that is gone has ended its request.
            answer.send(Ok(())).await.ok();
            while let Ok(Some(_)) = updates.recv().await {}
        });
    }

    /// Serves `connection` with `protocol` until it ends or [`Serving::close`] closes it.
    pub(crate) async fn accept(
        &self,
        protocol: &BlobsProtocol,
        connection: Connection,
    ) -> Result<(), AcceptError> {
        tokio::select! {
            served = protocol.accept(connection.clone()) => served,
            () = self.closed.cancelled() => {
                connection.close(0u32.into(), b"store closing");
                Ok(())
            }
        }
    }

    /// Holds `held` for `bound`, or until [`Serving::close`].
    pub(crate) fn hold(&self, held: TempTag, bound: Duration) {
        let closed = self.closed.clone();
        self.requests.spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(bound) => {}
                () = closed.cancelled() => {}
            }
            drop(held);
        });
    }

    /// Refuses new requests, closes every connection being served, and returns once each
    /// admitted request has ended.
    pub(crate) async fn close(&self) {
        self.closed.cancel();
        self.requests.close();
        self.requests.wait().await;
    }
}
