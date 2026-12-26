use std::{io, time::Duration};

use derive_more::Debug;
use futures::{StreamExt, stream};
use iroh::{
    Signature,
    endpoint::{Connection, RecvStream, SendStream},
    protocol::{AcceptError, ProtocolHandler},
};
use locket_core::{
    Author, Batch, Configuration, HostName, Key, Log, Position, PublicKey, Record, Signed,
};
use tokio::{io::AsyncReadExt, time::sleep};

use crate::{
    Net, Stream,
    wire::{self, Call},
};

/// Accepts logins.
#[derive(Debug)]
pub(crate) struct LoginHandler<S> {
    pub(crate) net: Net,
    pub(crate) locket: PublicKey,
    #[debug(skip)]
    pub(crate) login: S,
}

/// Serves the log.
#[derive(Debug)]
pub(crate) struct LogHandler<S> {
    pub(crate) net: Net,
    pub(crate) locket: PublicKey,
    #[debug(skip)]
    pub(crate) log: S,
}

/// Returns the first stream, and whether the peer holds the key of the locket.
async fn first_stream(
    connection: &Connection,
    locket: &PublicKey,
) -> io::Result<(SendStream, RecvStream, bool)> {
    let (to, mut from) = connection.accept_bi().await?;
    let mut signature = [0; Signature::LENGTH];
    AsyncReadExt::read_exact(&mut from, &mut signature).await?;
    let signature = Signature::from_bytes(&signature);
    let proven = locket.verify(&wire::proof(connection)?, &signature).is_ok();
    Ok((to, from, proven))
}

fn refuse(connection: &Connection) {
    connection.close(1u8.into(), b"this machine is not a member of the locket");
}

impl<S, F> ProtocolHandler for LoginHandler<S>
where
    S: Fn(Stream) -> F + Send + Sync + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    // r[key.authority]
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let (to, from, proven) = first_stream(&connection, &self.locket).await?;
        if proven {
            self.net.connected.send_replace(true);
            (self.login)(tokio::io::join(from, to)).await;
            // The peer closes the connection when it has received the last bytes.
            connection.closed().await;
        } else {
            refuse(&connection);
        }
        Ok(())
    }
}

impl<S, L> ProtocolHandler for LogHandler<S>
where
    S: Fn(Author) -> L + Send + Sync + 'static,
    L: Log + 'static,
{
    // r[log.members]
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let (.., proven) = first_stream(&connection, &self.locket).await?;
        let mut after = None;
        if proven {
            self.net.connected.send_replace(true);
            serve(&connection, &(self.log)(Author::Locket), true).await;
        } else if let Some(name) = self.member(connection.remote_id(), &mut after).await {
            self.net.connected.send_replace(true);
            self.net.hosts.send_modify(|hosts| *hosts.entry(name.clone()).or_default() += 1);
            let log = (self.log)(Author::Host(name.clone()));
            tokio::select! {
                () = serve(&connection, &log, false) => {}
                () = async {
                    while self.member(connection.remote_id(), &mut after).await.as_ref() == Some(&name) {}
                } => refuse(&connection),
            }
            sleep(Duration::from_secs(60)).await;
            self.net.hosts.send_modify(|hosts| {
                *hosts.entry(name).or_default() -= 1;
                hosts.retain(|_, connections| *connections > 0);
            });
        } else {
            refuse(&connection);
        }
        Ok(())
    }
}

impl<S, L> LogHandler<S>
where
    S: Fn(Author) -> L,
    L: Log,
{
    /// Returns the name of the host `id` in the current configuration, or in the next one after a
    /// position.
    async fn member(&self, id: PublicKey, after: &mut Option<Position>) -> Option<HostName> {
        let log = (self.log)(Author::Locket);
        let page = log.read(&[Key::of::<Signed<Configuration>>("")], *after).await;
        *after = Some(page.position);
        let signed = page.events.last()?.decode::<Signed<Configuration>>().ok()??;
        let hosts = signed.verify(&self.locket).ok()?.hosts;
        hosts.into_iter().find_map(|(name, system)| (system.id == id).then_some(name))
    }
}

/// Answers the calls of a peer until the connection ends.
async fn serve(connection: &Connection, log: &impl Log, holder: bool) {
    let streams = stream::unfold((), async |()| Some((connection.accept_bi().await.ok()?, ())));
    streams
        .for_each_concurrent(None, async |(to, from)| {
            let stopped = to.stopped();
            tokio::select! {
                answered = answer(to, from, log, holder) => {
                    if let Err(error) = answered {
                        tracing::warn!("a call of {} failed: {error}", connection.remote_id());
                    }
                }
                _ = stopped => {}
            }
        })
        .await;
}

async fn answer(to: SendStream, from: RecvStream, log: &impl Log, holder: bool) -> io::Result<()> {
    let (mut to, mut from) = wire::framed(to, from);
    match wire::receive(&mut from).await? {
        Call::Read(prefixes, mut after) => loop {
            let page = log.read(&prefixes, after).await;
            wire::send(&mut to, &page).await?;
            if after.replace(page.position).is_none() {
                return Ok(());
            }
        },
        Call::Append => {
            let answers = from.map(async |batch| {
                let batch: Batch = postcard::from_bytes(&batch?).map_err(io::Error::other)?;
                let deploys = |key: &Key| key.type_name() == Signed::<Configuration>::TYPE;
                if !holder && batch.events.keys().any(deploys) {
                    return Err(io::Error::other("only a holder of the locket's key can deploy"));
                }
                Ok(log.append(batch).await)
            });
            let mut answers = std::pin::pin!(answers.buffered(256));
            while let Some(answer) = answers.next().await {
                wire::send(&mut to, &answer?).await?;
            }
            Ok(())
        }
        Call::Store => wire::send(&mut to, &log.store(wire::receive_blob(from)).await?).await,
        Call::Load(digest) => {
            let contents = log.load(digest).await;
            wire::send(&mut to, &contents.is_some()).await?;
            match contents {
                Some(contents) => wire::send_blob(&mut to, contents).await,
                None => Ok(()),
            }
        }
    }
}
