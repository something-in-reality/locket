//! [`Dialled`]: the connection an irpc client sends its requests on.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use identity::EndpointId;
use iroh::endpoint::{ApplicationClose, Connection, ConnectionError, RecvStream, SendStream};
use irpc::RequestError;
use irpc::rpc::RemoteConnection;
use tokio::sync::Mutex;

use crate::endpoint::closed_so;
use crate::{Alpn, Endpoint, Error, NOT_ADMITTED};

/// The connection to a peer on one protocol, made on first use and again once it fails, as
/// irpc's `IrohLazyRemoteConnection` makes one, each within [`ANSWER`](crate::ANSWER). The
/// client bounds each request's wait.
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
    /// the open connection fails to open it, unless the peer refused this endpoint on it finally
    /// ([`Endpoint::refused`]).
    ///
    /// A refusal fails as the peer's close with [`NOT_ADMITTED`], and the next request connects
    /// again.
    fn open_bi(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<(SendStream, RecvStream), RequestError>> + Send>> {
        let this = self.clone();
        Box::pin(async move {
            let mut connection = this.0.connection.lock().await;
            if let Some(open) = connection.take() {
                match open.open_bi().await {
                    Ok(pair) => {
                        *connection = Some(open);
                        return Ok(pair);
                    }
                    Err(error)
                        if closed_so(&error) && this.0.endpoint.refused(this.0.peer).await =>
                    {
                        return Err(error.into());
                    }
                    Err(_) => {}
                }
            }
            let connected = this.0.endpoint.connect(this.0.peer, &this.0.alpn).await;
            let connected = connected.map_err(|error| match error {
                Error::Connect { source, .. } => RequestError::from(*source),
                Error::Refused { .. } => RequestError::from(refusal()),
                Error::TimedOut { .. } => RequestError::from(ConnectionError::TimedOut),
                Error::Alpn { .. } | Error::Bind { .. } => {
                    unreachable!("connect fails so: {error}")
                }
            })?;
            let opened = connection.insert(connected);
            Ok(opened.open_bi().await?)
        })
    }

    fn zero_rtt_rejected(&self) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }
}

/// The close of a connection the peer refused, as the peer sends it.
fn refusal() -> ConnectionError {
    ConnectionError::ApplicationClosed(ApplicationClose {
        error_code: NOT_ADMITTED,
        reason: b"not admitted".as_slice().into(),
    })
}
