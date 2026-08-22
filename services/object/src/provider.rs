//! The provider half's authorisation: a host serves the blobs it holds and
//! refuses writes into its store.
//!
//! Everything a store gains it gains from this host's own ingest or its own
//! pull, so the wire is read-only and a push is refused with
//! [`AbortReason::Permission`]. iroh-blobs decides that through the
//! [`EventSender`] its protocol handler is built with: a mask that intercepts,
//! and an answer to every event it raises. In 0.103 `EventSender::request`
//! reads [`EventMask::get`] for get, get-many, push and observe alike, so that
//! one mode is what reaches a push, and the answer below is what refuses it.

use iroh_blobs::BlobsProtocol;
use iroh_blobs::api::Store;
use iroh_blobs::provider::events::{
    AbortReason, ConnectMode, EventMask, EventSender, ObserveMode, ProviderMessage, RequestMode,
    ThrottleMode,
};
use tracing::warn;

/// How many events wait for [`answer`] before the provider does.
///
/// Every request raises one and every answer is a match arm, so the queue is
/// there to absorb a burst of concurrent requests, not to buffer work.
const EVENTS: usize = 32;

/// The events this host asks for: every request, so each is answered by name.
/// Connections are decided on the endpoint, where the rule covers every ALPN,
/// and transfers are not throttled.
const MASK: EventMask = EventMask {
    connected: ConnectMode::None,
    get: RequestMode::Intercept,
    get_many: RequestMode::Intercept,
    push: RequestMode::Disabled,
    observe: ObserveMode::Intercept,
    throttle: ThrottleMode::None,
};

/// Returns the provider half of `blobs`: reads are served, writes refused.
///
/// The answering half runs as a task the returned handler owns — the handler
/// holds the sending end, so dropping it ends the task.
///
/// # Panics
///
/// Panics unless a tokio runtime is running.
pub(crate) fn protocol(blobs: &Store) -> BlobsProtocol {
    let (events, mut raised) = EventSender::channel(EVENTS, MASK);
    tokio::spawn(async move {
        while let Some(event) = raised.recv().await {
            answer(event).await;
        }
    });
    BlobsProtocol::new(blobs, Some(events))
}

/// Answers one provider event: a read is served, a write refused.
async fn answer(event: ProviderMessage) {
    match event {
        ProviderMessage::PushRequestReceived(push) => {
            warn!(
                hash = %push.inner.request.hash,
                "refused a push: a store is written by its host's own ingest and its own pull"
            );
            push.tx.send(Err(AbortReason::Permission)).await.ok();
        }
        ProviderMessage::GetRequestReceived(read) => {
            read.tx.send(Ok(())).await.ok();
        }
        ProviderMessage::GetManyRequestReceived(read) => {
            read.tx.send(Ok(())).await.ok();
        }
        ProviderMessage::ObserveRequestReceived(read) => {
            read.tx.send(Ok(())).await.ok();
        }
        ProviderMessage::ClientConnected(connected) => {
            connected.tx.send(Ok(())).await.ok();
        }
        ProviderMessage::Throttle(throttle) => {
            throttle.tx.send(Ok(())).await.ok();
        }
        // The notifications, which carry no answer.
        ProviderMessage::ClientConnectedNotify(_)
        | ProviderMessage::ConnectionClosed(_)
        | ProviderMessage::GetRequestReceivedNotify(_)
        | ProviderMessage::GetManyRequestReceivedNotify(_)
        | ProviderMessage::PushRequestReceivedNotify(_)
        | ProviderMessage::ObserveRequestReceivedNotify(_) => {}
    }
}
