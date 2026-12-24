//! Calls between kernels.

use std::sync::Weak;
use std::time::Duration;

use identity::EndpointId;
use schema::kernel::Ping;
use schema::wire::Request;
pub(crate) use schema::wire::{Head, Sender};
use schema::{Error, Name, Result};

use crate::Message;
use crate::inner::Inner;
use crate::refused::Refused;

pub(crate) async fn call(
    endpoint: &net::Endpoint,
    (host, peer): (&Name, EndpointId),
    head: Head,
    message: Message,
) -> Result<Message> {
    let request = message.map(|values| Request { head, values });
    endpoint
        .call(peer, request)
        .await
        .map_err(|error| match error {
            net::Error::Answered(error) => error,
            source => Refused::Unreached {
                host: host.clone(),
                source,
            }
            .into(),
        })
}

/// The time a kernel is given to answer whether it can be reached.
const ANSWER: Duration = Duration::from_secs(30);

/// Returns whether the kernel `peer` answers the [`Ping`] of `head` within [`ANSWER`]. A refusal is
/// an answer too.
pub(crate) async fn answers(endpoint: &net::Endpoint, peer: EndpointId, head: Head) -> bool {
    let values = schema::encode(&Ping);
    let sent = endpoint.call(peer, Message::from(Request { head, values }));
    let answered = tokio::time::timeout(ANSWER, sent).await;
    matches!(answered, Ok(Ok(_) | Err(net::Error::Answered(_))))
}

/// The kernel as the other kernels call it.
pub(crate) struct Calls(pub(crate) Weak<Inner>);

impl net::Handler for Calls {
    fn admits(&self, peer: EndpointId) -> bool {
        self.0.upgrade().is_some_and(|inner| inner.member(peer))
    }

    /// Answers `request`. A refusal is one for now if the request names a newer declaration than
    /// the one that the kernel applies, which may admit it.
    async fn answer(&self, peer: EndpointId, request: Message<Request>) -> Result<Message> {
        let inner = self.0.upgrade().ok_or(Refused::Stopped)?;
        let Message { value, body } = request;
        let Request { head, values } = value;
        let behind = inner.serial() < head.serial;
        let message = Message {
            value: values,
            body,
        };
        match inner.inbound(peer, head, message).await {
            Err(Error::Reject(reason)) if behind => Err(Error::Retry(format!(
                "{reason}, by a declaration older than the sender's"
            ))),
            answered => answered,
        }
    }
}
