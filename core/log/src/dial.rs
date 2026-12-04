//! [`Dialled`]: the connection to a log's endpoint on [`ALPN`].

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use identity::EndpointId;
use iroh::Endpoint;
use iroh::endpoint::{ConnectError, Connection, RecvStream, SendStream};
use irpc::RequestError;
use irpc::rpc::RemoteConnection;
use tokio::sync::Mutex;

use crate::ALPN;
use crate::protocol::Protocol;

/// The connection to a log's endpoint on [`ALPN`], made on first use and again once it fails, as
/// irpc's `IrohLazyRemoteConnection` makes one.
#[derive(Clone)]
pub(crate) struct Dialled(Arc<Inner>);

/// The endpoint that dials, the log's endpoint, and the connection once made.
struct Inner {
    endpoint: Endpoint,
    log: EndpointId,
    connection: Mutex<Option<Connection>>,
}

/// Returns the connection to the log at `log`, dialled with `endpoint`.
pub(crate) fn dial(endpoint: &Endpoint, log: impl Into<EndpointId>) -> Dialled {
    Dialled(Arc::new(Inner {
        endpoint: endpoint.clone(),
        log: log.into(),
        connection: Mutex::new(None),
    }))
}

impl Dialled {
    /// Returns the log's client over this connection.
    pub(crate) fn client(&self) -> irpc::Client<Protocol> {
        irpc::Client::boxed(self.clone())
    }

    /// Connects to the log's endpoint.
    async fn connect(&self) -> Result<Connection, ConnectError> {
        self.0.endpoint.connect(self.0.log, ALPN).await
    }
}

impl fmt::Debug for Dialled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Dialled").field(&self.0.log).finish()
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
            let opened = connection.insert(this.connect().await?);
            Ok(opened.open_bi().await?)
        })
    }

    fn zero_rtt_rejected(&self) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }
}
