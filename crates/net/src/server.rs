use std::{io, time::Duration};

use derive_more::Debug;
use futures::{StreamExt, future::BoxFuture, stream};
use iroh::{
    Signature,
    endpoint::{Connection, RecvStream, SendStream},
    protocol::{AcceptError, ProtocolHandler},
};
use locket_core::{Author, Configuration, HostName, Key, Log, Position, PublicKey, Record, Signed};
use tokio::time::sleep;

use crate::{
    Net, Stream,
    wire::{self, Call},
};

/// The type that only a holder of the locket's key can publish.
const CONFIGURATION: &str = Signed::<Configuration>::TYPE;

/// Accepts connections.
#[derive(Debug)]
#[debug("Handler")]
pub(crate) struct Handler<L> {
    pub(crate) net: Net,
    pub(crate) locket: PublicKey,
    pub(crate) log: Option<Box<dyn Fn(Author) -> L + Send + Sync>>,
    pub(crate) login: Box<dyn Fn(Stream) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl<L: Log + 'static> ProtocolHandler for Handler<L> {
    // r[log.members] r[key.authority]
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let (id, mut after) = (connection.remote_id(), None);
        let mut proof = [0; Signature::LENGTH];
        let mut first = connection.accept_uni().await?;
        first.read_exact(&mut proof).await.map_err(AcceptError::from_err)?;
        let proof = Signature::from_bytes(&proof);
        let peer = if self.locket.verify(&wire::proof(&connection)?, &proof).is_ok() {
            Author::Locket
        } else if let Some(name) = self.member(id, &mut after).await {
            Author::Host(name)
        } else {
            connection.close(1u8.into(), b"this machine is not a member of the locket");
            return Ok(());
        };
        self.net.connected.send_replace(true);
        let Author::Host(name) = &peer else {
            self.serve(&connection, &peer).await;
            return Ok(());
        };
        self.net.hosts.send_modify(|hosts| *hosts.entry(name.clone()).or_default() += 1);
        tokio::select! {
            () = self.serve(&connection, &peer) => {}
            () = async { while self.member(id, &mut after).await.as_ref() == Some(name) {} } => {}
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
    /// Returns the name of the host `id` in the current configuration, or in the next one after a
    /// position.
    async fn member(&self, id: PublicKey, after: &mut Option<Position>) -> Option<HostName> {
        let log = self.log.as_ref()?(Author::Locket);
        let page = log.read(&[Key::of::<Signed<Configuration>>("")], *after).await;
        *after = Some(page.position);
        let signed = page.events.last()?.decode::<Signed<Configuration>>().ok()??;
        let hosts = signed.verify(&self.locket).ok()?.hosts;
        hosts.into_iter().find_map(|(name, system)| (system.id == id).then_some(name))
    }

    /// Answers the calls of a peer until the connection ends.
    async fn serve(&self, connection: &Connection, peer: &Author) {
        let log = self.log.as_ref().map(|log| log(peer.clone()));
        stream::unfold((), async |()| Some((connection.accept_bi().await.ok()?, ())))
            .for_each_concurrent(None, async |(to, from)| {
                if let Err(error) = self.answer(to, from, log.as_ref(), peer).await {
                    tracing::debug!("a call of {} ended: {error}", connection.remote_id());
                }
            })
            .await;
    }

    async fn answer(
        &self,
        mut to: SendStream,
        mut from: RecvStream,
        log: Option<&L>,
        peer: &Author,
    ) -> io::Result<()> {
        match (wire::receive(&mut from).await?, log) {
            (Call::Read(prefixes, mut after), Some(log)) => loop {
                let page = tokio::select! {
                    page = log.read(&prefixes, after) => page,
                    _ = to.stopped() => return Ok(()),
                };
                wire::send(&mut to, &page).await?;
                if after.replace(page.position).is_none() {
                    return Ok(());
                }
            },
            (Call::Append(batch), Some(log))
                if *peer == Author::Locket
                    || !batch.events.keys().any(|key| key.type_name() == CONFIGURATION) =>
            {
                wire::send(&mut to, &log.append(batch).await).await
            }
            (Call::Store, Some(log)) => {
                wire::send(&mut to, &log.store(wire::receive_blob(from)).await?).await
            }
            (Call::Load(digest), Some(log)) => {
                let Some(contents) = log.load(digest).await else {
                    return wire::send(&mut to, &false).await;
                };
                wire::send(&mut to, &true).await?;
                wire::send_blob(&mut to, contents).await
            }
            (Call::Login, _) if *peer == Author::Locket => {
                (self.login)(tokio::io::join(from, to)).await;
                Ok(())
            }
            _ => Err(io::ErrorKind::PermissionDenied.into()),
        }
    }
}
