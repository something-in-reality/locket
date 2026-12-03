//! [`Serving`], the requests a store serves, admitted while it is open.

use std::future::Future;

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

use crate::bucket::Backing;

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
/// ends, once the request is admitted. A get, get-many or observe request of a store with a
/// bucket is admitted once the store holds the blobs asked for, read through from the bucket
/// where it lacks them, and it holds them until the request ends, so the collector evicts none
/// of them while they are served; an observe request first waits until the bucket holds its
/// blob, so a peer observing the store sees a blob whole once it is in the bucket, which
/// [`Store::await_completion`](crate::Store::await_completion) waits for. A read through that
/// fails is logged and the request served what the store holds. iroh-blobs waits on the
/// admission before it serves, and the requester's connection is kept alive meanwhile by iroh's
/// QUIC keep-alive. A request is admitted while the store is open and tracked until it ends;
/// [`close`] refuses new ones, closes every connection being served, and returns once each
/// admitted request has ended, so the store then closes under no reader. The uploader's own task
/// is tracked and ended the same way.
///
/// [`close`]: Serving::close
#[derive(Debug, Clone)]
pub(crate) struct Serving {
    /// The task that admits requests, each request until it ends, and the uploader's task.
    requests: TaskTracker,
    /// Cancelled by [`Serving::close`], ending the admitting task and every [`Serving::accept`].
    closed: CancellationToken,
}

impl Serving {
    /// Returns the protocol serving `blobs`, holding what a request asks for of a store with
    /// a bucket, through `backing`, with each request put to a new `Serving`.
    pub(crate) fn protocol(
        blobs: &iroh_blobs::api::Store,
        backing: Option<Backing>,
    ) -> (BlobsProtocol, Serving) {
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
                        let (backing, get) = (backing.clone(), request.inner.request.clone());
                        let restored = async move {
                            match backing {
                                Some(backing) => backing.hold_requested(&get).await,
                                None => Vec::new(),
                            }
                        };
                        admitting.admit(restored, request.tx, request.rx);
                    }
                    Some(ProviderMessage::GetManyRequestReceived(request)) => {
                        let (backing, get) = (backing.clone(), request.inner.request.clone());
                        let restored = async move {
                            match backing {
                                Some(backing) => {
                                    backing.hold_many(get.hashes.iter().copied()).await
                                }
                                None => Vec::new(),
                            }
                        };
                        admitting.admit(restored, request.tx, request.rx);
                    }
                    Some(ProviderMessage::ObserveRequestReceived(request)) => {
                        let (backing, hash) = (backing.clone(), request.inner.request.hash);
                        let held = async move {
                            match backing {
                                Some(backing) => {
                                    backing.stored([hash]).await;
                                    backing.hold_many([hash]).await
                                }
                                None => Vec::new(),
                            }
                        };
                        admitting.admit(held, request.tx, request.rx);
                    }
                    // EVENTS asks for no other message.
                    Some(_) => {}
                }
            }
        });
        (BlobsProtocol::new(blobs, Some(events)), serving)
    }

    /// Admits a request once `restored` holds what it asks for, holding that and tracking
    /// the request until `updates` ends, which it does as the request ends. A request still
    /// restoring when the store closes is refused.
    fn admit(
        &self,
        restored: impl Future<Output = Vec<TempTag>> + Send + 'static,
        answer: oneshot::Sender<Result<(), AbortReason>>,
        mut updates: mpsc::Receiver<RequestUpdate>,
    ) {
        let closed = self.closed.clone();
        self.requests.spawn(async move {
            let _held = tokio::select! {
                () = closed.cancelled() => return,
                held = restored => held,
            };
            // A requester that is gone has ended its request.
            answer.send(Ok(())).await.ok();
            while let Ok(Some(_)) = updates.recv().await {}
        });
    }

    /// Runs `task` until [`Serving::close`].
    pub(crate) fn run(&self, task: impl Future<Output = ()> + Send + 'static) {
        let closed = self.closed.clone();
        self.requests.spawn(async move {
            tokio::select! {
                () = closed.cancelled() => {}
                () = task => {}
            }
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

    /// Refuses new requests, closes every connection being served, and returns once each
    /// admitted request and the uploader's task have ended.
    pub(crate) async fn close(&self) {
        self.closed.cancel();
        self.requests.close();
        self.requests.wait().await;
    }
}
