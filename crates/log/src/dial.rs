//! [`Dialled`]: the connection to a log's endpoint, offering each of [`ALPNS`].

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use identity::EndpointId;
use iroh::Endpoint;
use iroh::endpoint::{ConnectError, ConnectOptions, Connection, RecvStream, SendStream};
use irpc::RequestError;
use irpc::rpc::RemoteConnection;
use tokio::sync::Mutex;

use crate::ALPNS;
use crate::protocol::Protocol;

/// The connection to a log's endpoint, made on first use and again once it fails, as irpc's
/// `IrohLazyRemoteConnection` makes one, offering each of [`ALPNS`]; the log's endpoint picks the
/// newest it serves.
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

    /// Returns whether the log's endpoint serves the newest of [`ALPNS`], connecting if there is
    /// no open connection.
    ///
    /// # Errors
    ///
    /// The connection failing to be made.
    pub(crate) async fn newest(&self) -> Result<bool, ConnectError> {
        let mut connection = self.0.connection.lock().await;
        let open = connection
            .as_ref()
            .filter(|connection| connection.close_reason().is_none());
        let alpn = match open {
            Some(open) => open.alpn().to_vec(),
            None => connection.insert(self.connect().await?).alpn().to_vec(),
        };
        Ok(alpn == ALPNS[0])
    }

    /// Connects to the log's endpoint, offering each of [`ALPNS`].
    async fn connect(&self) -> Result<Connection, ConnectError> {
        let [newest, previous @ ..] = ALPNS;
        let previous = previous.iter().map(|alpn| alpn.to_vec()).collect();
        let options = ConnectOptions::new().with_additional_alpns(previous);
        let connecting = self
            .0
            .endpoint
            .connect_with_opts(self.0.log, newest, options)
            .await?;
        Ok(connecting.await?)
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
