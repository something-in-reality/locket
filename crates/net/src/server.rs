use std::{io, time::Duration};

use derive_more::Debug;
use futures::{StreamExt, future::BoxFuture, stream};
use iroh::{
    Signature,
    endpoint::{Connection, RecvStream, SendStream},
    protocol::{AcceptError, ProtocolHandler},
};
use locket_core::{Author, Configuration, Log, Record, Signed};
use tokio::time::sleep;

use crate::{
    Net, Protocol, Stream,
    wire::{self, Call},
};

/// The type that only a holder of the locket's key can publish.
const CONFIGURATION: &str = Signed::<Configuration>::TYPE;

/// Accepts connections.
#[derive(Debug)]
#[debug("Handler")]
pub(crate) struct Handler<L> {
    pub(crate) net: Net,
    pub(crate) log: Option<Box<dyn Fn(Author) -> BoxFuture<'static, L> + Send + Sync>>,
    pub(crate) stream:
        Box<dyn Fn(Author, Protocol, Stream) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl<L: Log + 'static> ProtocolHandler for Handler<L> {
    // r[log.members] r[key.authority]
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let mut proof = [0; Signature::LENGTH];
        let mut first = connection.accept_uni().await?;
        first.read_exact(&mut proof).await.map_err(AcceptError::from_err)?;
        let proof = Signature::from_bytes(&proof);
        if self.net.locket.verify(&wire::proof(&connection)?, &proof).is_ok() {
            self.net.count(&connection);
            self.serve(&connection, &Author::Locket).await;
            return Ok(());
        }
        let (id, mut state) = (connection.remote_id(), self.net.state().await);
        let name = state.borrow().name(id).cloned();
        let Some(name) = name else {
            connection.close(1u8.into(), b"this machine is not a member of the locket");
            return Ok(());
        };
        let peer = Author::Host(name.clone());
        self.net.count(&connection);
        self.net.hosts.send_modify(|hosts| *hosts.entry(name.clone()).or_default() += 1);
        tokio::select! {
            () = self.serve(&connection, &peer) => {}
            _ = state.wait_for(|state| state.name(id) != Some(&name)) => {}
        }
        connection.close(1u8.into(), b"this host was removed");
        sleep(Duration::from_secs(60)).await;
        self.net.hosts.send_modify(|hosts| {
            *hosts.entry(name.clone()).or_default() -= 1;
            hosts.retain(|_, connections| *connections > 0);
        });
        Ok(())
    }
}

impl<L: Log> Handler<L> {
    /// Answers the calls of a peer until the connection ends.
    async fn serve(&self, connection: &Connection, peer: &Author) {
        stream::unfold((), async |()| Some((connection.accept_bi().await.ok()?, ())))
            .for_each_concurrent(None, async |(to, from)| {
                if let Err(error) = self.answer(to, from, peer).await {
                    tracing::debug!("a call of {} ended: {error}", connection.remote_id());
                }
            })
            .await;
    }

    async fn answer(
        &self,
        mut to: SendStream,
        mut from: RecvStream,
        peer: &Author,
    ) -> io::Result<()> {
        let call = wire::receive(&mut from).await?;
        if let Call::Stream(protocol) = call {
            // r[key.authority]
            if (protocol == Protocol::Login) != (*peer == Author::Locket) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            (self.stream)(peer.clone(), protocol, tokio::io::join(from, to)).await;
            return Ok(());
        }
        let log = self.log.as_ref().ok_or(io::ErrorKind::Unsupported)?(peer.clone()).await;
        match call {
            Call::Read(prefixes, mut after) => loop {
                let page = tokio::select! {
                    page = log.read(&prefixes, after) => page,
                    _ = to.stopped() => return Ok(()),
                };
                wire::send(&mut to, &page).await?;
                if after.replace(page.position).is_none() {
                    return Ok(());
                }
            },
            Call::Append(batch)
                if *peer == Author::Locket
                    || !batch.events.keys().any(|key| key.type_name() == CONFIGURATION) =>
            {
                wire::send(&mut to, &log.append(batch).await).await
            }
            Call::Store => {
                wire::send(&mut to, &log.store(wire::receive_blob(from, None)).await?).await
            }
            Call::Load(digest, offset) => {
                let Some(contents) = log.load(digest, offset).await else {
                    return wire::send(&mut to, &false).await;
                };
                wire::send(&mut to, &true).await?;
                wire::send_blob(&mut to, contents).await
            }
            _ => Err(io::ErrorKind::PermissionDenied.into()),
        }
    }
}
