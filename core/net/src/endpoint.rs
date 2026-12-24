use std::collections::BTreeSet;
use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use identity::{EndpointId, RelayUrl, SecretKey};
use schema::wire::Request;
use tokio::sync::watch;

use crate::call::{self, Duplex};
use crate::iroh::Iroh;
use crate::{Message, Result};

/// This host among the others. Clones share it.
#[derive(Clone)]
pub struct Endpoint(pub(crate) Arc<dyn Transport>);

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Endpoint")
    }
}

/// What answers the calls of the other hosts.
pub trait Handler: Send + Sync + 'static {
    /// Returns whether `peer`, whose key iroh has verified, may call. It is asked as each call
    /// arrives, before anything of it is read; a peer that may not is disconnected.
    fn admits(&self, peer: EndpointId) -> bool;

    /// Answers the call `request` of `peer`. Dropped once the caller has gone.
    fn answer(
        &self,
        peer: EndpointId,
        request: Message<Request>,
    ) -> impl Future<Output = schema::Result<Message>> + Send;
}

impl Endpoint {
    /// Binds iroh with its own relays, and `relay`, the locket's, beside them. With `port`, it is
    /// reached at that port on IPv4. It publishes no address: hosts find each other by the relays.
    pub async fn bind(
        key: SecretKey,
        relay: Option<RelayUrl>,
        port: Option<u16>,
    ) -> Result<Endpoint> {
        let endpoint = Endpoint::iroh(crate::iroh::bind(key, port).await?);
        endpoint.relay(relay).await;
        Ok(endpoint)
    }

    /// Uses `endpoint`, which is bound.
    pub fn iroh(endpoint: iroh::Endpoint) -> Endpoint {
        Endpoint(Arc::new(Iroh::new(endpoint)))
    }

    /// Sends `request` to the host `to`, once, and returns its answer. The call ends once the
    /// returned future or the answer's body is dropped.
    pub async fn call(&self, to: EndpointId, request: Message<Request>) -> Result<Message> {
        call::ask(self.0.open(to).await?, request).await
    }

    /// Has `handler` answer every call from now on, until the endpoint closes.
    pub fn serve(&self, handler: impl Handler) {
        self.0.serve(Arc::new(Arc::new(handler)));
    }

    /// Uses `relay` beside iroh's, in place of the one before.
    pub async fn relay(&self, relay: Option<RelayUrl>) {
        self.0.relay(relay).await;
    }

    /// Returns a receiver of the addresses at which the host is reached.
    pub fn addresses(&self) -> watch::Receiver<BTreeSet<IpAddr>> {
        self.0.addresses()
    }

    /// Ends every call, tells the other hosts, and closes.
    pub async fn close(&self) {
        self.0.close().await;
    }
}

/// What joins the hosts: it opens a stream for each call.
pub(crate) trait Transport: Send + Sync + 'static {
    fn open(&self, to: EndpointId) -> BoxFuture<'_, Result<Box<dyn Duplex>>>;
    fn serve(&self, service: Arc<dyn Service>);
    fn relay(&self, relay: Option<RelayUrl>) -> BoxFuture<'_, ()>;
    fn addresses(&self) -> watch::Receiver<BTreeSet<IpAddr>>;
    fn close(&self) -> BoxFuture<'_, ()>;
}

/// A [`Handler`] as a transport uses it.
pub(crate) trait Service: Send + Sync + 'static {
    fn admits(&self, peer: EndpointId) -> bool;
    /// Answers the call that `peer`, which is admitted, makes on `stream`.
    fn answer_on(&self, peer: EndpointId, stream: Box<dyn Duplex>) -> BoxFuture<'static, ()>;
}

impl<H: Handler> Service for Arc<H> {
    fn admits(&self, peer: EndpointId) -> bool {
        H::admits(self, peer)
    }

    fn answer_on(&self, peer: EndpointId, stream: Box<dyn Duplex>) -> BoxFuture<'static, ()> {
        let handler = Arc::clone(self);
        async move {
            let answered = call::answer(stream, |request| handler.answer(peer, request)).await;
            if let Err(error) = answered {
                tracing::debug!("no call of `{peer}`: {}", schema::Report::new(&error));
            }
        }
        .boxed()
    }
}
