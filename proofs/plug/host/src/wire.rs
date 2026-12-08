//! The wire between kernels: irpc over an iroh connection on [`ALPN`].

use std::sync::Weak;

use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use irpc::WithChannels;
use irpc::channel::oneshot;
use irpc::rpc_requests;
use serde::{Deserialize, Serialize};

use crate::kernel::{Inner, Kernel};
use crate::plug::{Caller, Placement, Refusal};

/// The protocol's ALPN.
pub const ALPN: &str = "locket/kernel/1";

/// The requests a kernel answers another.
#[rpc_requests(message = Message)]
#[derive(Debug, Serialize, Deserialize)]
pub enum Protocol {
    /// Asks component `to` of the receiving host for component `from` of the sending host.
    #[rpc(tx = oneshot::Sender<Result<Vec<u8>, Refusal>>)]
    #[wrap(Ask)]
    Ask {
        from: String,
        to: String,
        request: Vec<u8>,
    },
}

/// The handler of [`ALPN`]: each request delivered to a component of this kernel, its caller
/// the component it names on the host the connection's key is.
#[derive(Debug, Clone)]
pub(crate) struct Wire(pub(crate) Weak<Inner>);

impl ProtocolHandler for Wire {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let peer = connection.remote_id();
        loop {
            let message = match irpc::rpc::read_request::<Protocol>(&connection).await {
                Ok(Some(message)) => message,
                Ok(None) => return Ok(()),
                Err(_) if connection.close_reason().is_some() => return Ok(()),
                Err(error) => return Err(error.into()),
            };
            let Some(kernel) = self.0.upgrade().map(Kernel) else {
                return Ok(());
            };
            tokio::spawn(async move {
                let Message::Ask(WithChannels { inner: Ask { from, to, request }, tx, .. }) = message;
                let reply = match kernel.host_of(&peer) {
                    Some(host) => {
                        let caller = Caller::Component(Placement { component: from, host });
                        kernel.deliver(&to, caller, request).await
                    }
                    None => Err(Refusal::Reject(format!("`{peer}` is no host of the locket"))),
                };
                drop(tx.send(reply).await);
            });
        }
    }
}
