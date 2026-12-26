use std::{
    collections::HashMap, collections::HashSet, error::Error, io, pin::pin, sync::Arc,
    time::Duration,
};

use iroh::endpoint::{Connection, RecvStream, SendStream};
use locket_core::{AppendError, Batch, Digest, Key, Log, Page, Position, PublicKey};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncSeekExt},
    sync::Mutex,
    time::sleep,
};
use tokio_util::io::InspectReader;

use crate::{
    Net,
    wire::{self, Call},
};

/// The log of another host.
#[derive(Clone)]
pub(crate) struct Client {
    net: Net,
    host: PublicKey,
    connection: Arc<Mutex<Option<Connection>>>,
    /// For the prefixes of a `read` with a position: the position of the last page, and the stream
    /// on which the next one arrives.
    pages: Arc<Mutex<Pages>>,
}

type Pages = HashMap<Vec<Key>, (Position, RecvStream)>;

impl Client {
    pub(crate) fn new(net: Net, host: PublicKey) -> Self {
        Self { net, host, connection: Arc::default(), pages: Arc::default() }
    }

    /// Opens a stream, on a new connection if there is none.
    async fn call(&self, call: &Call) -> io::Result<(SendStream, RecvStream)> {
        let mut current = self.connection.lock().await;
        let connection = match current.take().filter(|it| it.close_reason().is_none()) {
            Some(connection) => connection,
            None => self.net.connect(self.host).await?,
        };
        let connection = current.insert(connection).clone();
        drop(current);
        wire::call(&connection, call).await
    }
}

impl Log for Client {
    fn ordered(&self) -> Self {
        self.clone()
    }

    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        retry(|| async {
            let open = self.pages.lock().await.remove(prefixes);
            let mut from = match open.filter(|(position, _)| Some(*position) == after) {
                Some((_, from)) => from,
                None => self.call(&Call::Read(prefixes.to_vec(), after)).await?.1,
            };
            let page: Page = wire::receive(&mut from).await?;
            if after.is_some() {
                self.pages.lock().await.insert(prefixes.to_vec(), (page.position, from));
            }
            Ok(page)
        })
        .await
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        let call = Call::Append(batch);
        retry(|| async { wire::receive(&mut self.call(&call).await?.1).await }).await
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        let file = tempfile::tempfile()?;
        tokio::io::copy(&mut pin!(contents), &mut File::from_std(file.try_clone()?)).await?;
        Ok(retry(|| async {
            let mut file = File::from_std(file.try_clone()?);
            file.rewind().await?;
            let (mut to, mut from) = self.call(&Call::Store).await?;
            wire::send_blob(&mut to, file).await?;
            wire::receive(&mut from).await
        })
        .await)
    }

    async fn load(&self, digest: Digest) -> Option<impl AsyncRead + Send> {
        retry(|| async {
            let (_to, mut from) = self.call(&Call::Load(digest)).await?;
            if !wire::receive(&mut from).await? {
                return Ok(None);
            }
            let mut file = File::from_std(tempfile::tempfile()?);
            let mut hasher = blake3::Hasher::new();
            let contents = InspectReader::new(wire::receive_blob(from), |part| {
                hasher.update(part);
            });
            tokio::io::copy(&mut pin!(contents), &mut file).await?;
            if Digest::from(hasher.finalize()) != digest {
                return Err(io::Error::other("the contents do not have the digest"));
            }
            file.rewind().await?;
            Ok(Some(file))
        })
        .await
    }
}

/// Repeats `operation` until it succeeds. The journal gets each cause of a failure once.
async fn retry<T, F: Future<Output = io::Result<T>>>(operation: impl Fn() -> F) -> T {
    let mut causes = HashSet::new();
    loop {
        match operation().await {
            Ok(value) => return value,
            Err(error) => {
                let cause = error.source().unwrap_or(&error).to_string();
                if causes.insert(cause.clone()) {
                    tracing::warn!("the log is unavailable: {cause}");
                }
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}
