use std::io;
use std::sync::Arc;

use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use locket_core::{Accepted, PublicKey};
use tokio::net::UnixListener;
use tokio::sync::watch;

use crate::wire::{self, Call, Purpose, Reader, Writer};
use crate::{Error, Log};

// r[stream.member]
/// Decides whether a host whose newest deployment is `newest` accepts a stream from `peer`.
fn accepts(newest: Option<&Accepted>, peer: &PublicKey, purpose: &Purpose) -> bool {
    match (purpose, newest) {
        (Purpose::Log(_), Some(newest)) => {
            *peer == newest.locket || newest.members.get(peer).is_some()
        }
        // The log accepts an authorized deployment, and no other event without one.
        (Purpose::Log(call), None) => matches!(call, Call::Append(_)),
    }
}

/// Serves the streams of other hosts.
#[derive(Debug)]
pub(crate) struct Handler<L> {
    pub(crate) log: Arc<L>,
    pub(crate) newest: watch::Receiver<Option<Arc<Accepted>>>,
}

impl<L: Log> ProtocolHandler for Handler<L> {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let peer = connection.remote_id();
        loop {
            let (writer, reader) = connection.accept_bi().await?;
            let (log, newest) = (Arc::clone(&self.log), self.newest.clone());
            spawn(Box::new(reader), Box::new(writer), log, move |purpose| {
                accepts(newest.borrow().as_deref(), &peer, purpose)
            });
        }
    }
}

/// Serves `log` at a Unix socket to every process that can open it.
///
/// # Errors
///
/// Returns an error if the socket fails.
pub async fn serve_socket(listener: UnixListener, log: impl Log) -> io::Result<()> {
    let log = Arc::new(log);
    loop {
        let (reader, writer) = listener.accept().await?.0.into_split();
        spawn(Box::new(reader), Box::new(writer), Arc::clone(&log), |_| {
            true
        });
    }
}

fn spawn<L: Log>(
    reader: Reader,
    writer: Writer,
    log: Arc<L>,
    accepts: impl FnOnce(&Purpose) -> bool + Send + 'static,
) {
    tokio::spawn(async move {
        if let Err(error) = serve(reader, writer, &*log, accepts).await {
            tracing::debug!("a stream ended early: {error}");
        }
    });
}

/// Serves one stream.
async fn serve(
    mut reader: Reader,
    mut writer: Writer,
    log: &impl Log,
    accepts: impl FnOnce(&Purpose) -> bool,
) -> io::Result<()> {
    let purpose = wire::read(&mut reader).await?;
    if !accepts(&purpose) {
        let error = Error::Rejected("the host does not accept this stream from this peer".into());
        return wire::write(&mut writer, &Err::<(), _>(error)).await;
    }
    match purpose {
        Purpose::Log(Call::Append(events)) => {
            wire::write(&mut writer, &log.append(events).await).await
        }
        Purpose::Log(Call::Read(prefix, after)) => {
            wire::write(&mut writer, &log.read(&prefix, after).await).await
        }
        Purpose::Log(Call::PutBlob) => {
            let stored = log.put_blob(wire::read_blob(reader)).await;
            wire::write(&mut writer, &stored).await
        }
        Purpose::Log(Call::GetBlob(digest, offset)) => {
            let found = log.get_blob(digest, offset).await;
            wire::write(&mut writer, &found.as_ref().map(|_| ())).await?;
            match found {
                Ok(contents) => wire::write_blob(writer, contents).await,
                Err(_) => Ok(()),
            }
        }
    }
}
