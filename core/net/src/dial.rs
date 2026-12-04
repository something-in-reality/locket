//! [`Dialled`]: the connection an irpc client sends its requests on.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use identity::EndpointId;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use irpc::RequestError;
use irpc::rpc::RemoteConnection;
use tokio::sync::Mutex;

use crate::{Alpn, Endpoint};

/// The connection to a peer on one protocol, made on first use and again once it fails, as
/// irpc's `IrohLazyRemoteConnection` makes one. The client bounds each request's wait, the
/// connection's among it.
#[derive(Clone)]
pub(crate) struct Dialled(Arc<Inner>);

/// The endpoint that dials, the peer and its protocol, and the connection once made.
struct Inner {
    endpoint: Endpoint,
    peer: EndpointId,
    alpn: Alpn,
    connection: Mutex<Option<Connection>>,
}

impl Dialled {
    /// Returns the connection to `peer` on `alpn`, dialled from `endpoint`.
    pub(crate) fn new(endpoint: Endpoint, peer: EndpointId, alpn: Alpn) -> Dialled {
        Dialled(Arc::new(Inner {
            endpoint,
            peer,
            alpn,
            connection: Mutex::new(None),
        }))
    }
}

impl fmt::Debug for Dialled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Dialled")
            .field(&self.0.peer)
            .field(&self.0.alpn)
            .finish()
    }
}

impl RemoteConnection for Dialled {
    fn clone_boxed(&self) -> Box<dyn RemoteConnection> {
        Box::new(self.clone())
    }

    /// Opens a stream on the open connection, or else on a new one, connecting again once when
    /// the open connection fails to open it.
    fn open_bi(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<(SendStream, RecvStream), RequestError>> + Send>> {
        let this = self.clone();
        Box::pin(async move {
            let mut connection = this.0.connection.lock().await;
            if let Some(open) = connection.as_ref()
                && let Ok(pair) = open.open_bi().await
            {
                return Ok(pair);
            }
            *connection = None;
            let endpoint = this.0.endpoint.get_ref();
            let connected = endpoint
                .connect(this.0.peer, this.0.alpn.as_bytes())
                .await?;
            let opened = connection.insert(connected);
            Ok(opened.open_bi().await?)
        })
    }

    fn zero_rtt_rejected(&self) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }
}
