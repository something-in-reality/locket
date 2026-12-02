//! [`Serving`], the requests a store serves, admitted while it is open.

use std::sync::{Arc, Mutex};

use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler as _};
use iroh_blobs::BlobsProtocol;
use iroh_blobs::provider::events::{
    AbortReason, EventMask, EventSender, ObserveMode, ProviderMessage, RequestMode, RequestUpdate,
};
use irpc::channel::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// The store's event mask: iroh-blobs' defaults, which refuse a push, with every get, get-many
/// and observe request put to [`Serving`] to admit. Observe requests are those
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
/// ends. A request is admitted while the store is open and tracked until it ends; [`close`]
/// refuses new ones, closes every connection being served, and returns once each admitted request
/// has ended, so the store then closes under no reader.
///
/// [`close`]: Serving::close
#[derive(Debug, Clone, Default)]
pub(crate) struct Serving {
    /// The admitted requests, each until it ends; `None` once closed.
    requests: Arc<Mutex<Option<TaskTracker>>>,
    /// Cancelled by [`Serving::close`], ending every [`Serving::accept`].
    closed: CancellationToken,
}

impl Serving {
    /// Returns the protocol serving `blobs`, with each request put to a new `Serving`.
    pub(crate) fn protocol(blobs: &iroh_blobs::api::Store) -> (BlobsProtocol, Serving) {
        let (events, mut messages) = EventSender::channel(32, EVENTS);
        let serving = Serving {
            requests: Arc::new(Mutex::new(Some(TaskTracker::new()))),
            ..Serving::default()
        };
        let admitting = serving.clone();
        // Ends when the protocol, which holds the sender, is dropped.
        tokio::spawn(async move {
            while let Some(message) = messages.recv().await {
                match message {
                    ProviderMessage::GetRequestReceived(request) => {
                        admitting.admit(request.tx, request.rx).await;
                    }
                    ProviderMessage::GetManyRequestReceived(request) => {
                        admitting.admit(request.tx, request.rx).await;
                    }
                    ProviderMessage::ObserveRequestReceived(request) => {
                        admitting.admit(request.tx, request.rx).await;
                    }
                    // EVENTS asks for no other message.
                    _ => {}
                }
            }
        });
        (BlobsProtocol::new(blobs, Some(events)), serving)
    }

    /// Admits a request while open, tracking it until `updates` ends, which it does as the request
    /// ends; once closed, refuses it.
    async fn admit(
        &self,
        answer: oneshot::Sender<Result<(), AbortReason>>,
        mut updates: mpsc::Receiver<RequestUpdate>,
    ) {
        let admitted = match &*self.requests.lock().expect("no holder of the lock panics") {
            Some(requests) => {
                requests.spawn(async move { while let Ok(Some(_)) = updates.recv().await {} });
                Ok(())
            }
            None => Err(AbortReason::Permission),
        };
        // A requester that is gone has ended its request.
        answer.send(admitted).await.ok();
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

    /// Refuses new requests, closes every connection being served, and returns once each
    /// admitted request has ended.
    pub(crate) async fn close(&self) {
        let requests = self
            .requests
            .lock()
            .expect("no holder of the lock panics")
            .take();
        self.closed.cancel();
        if let Some(requests) = requests {
            requests.close();
            requests.wait().await;
        }
    }
}
