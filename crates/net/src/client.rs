use std::{
    collections::HashMap, collections::HashSet, error::Error, io, pin::pin, sync::Arc,
    time::Duration,
};

use iroh::endpoint::RecvStream;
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
    /// For the prefixes of a `read` with a position: the position of the last page, and the stream
    /// on which the next one arrives.
    pages: Arc<Mutex<Pages>>,
    /// The greatest position in a reply.
    position: Arc<Mutex<Position>>,
}

type Pages = HashMap<Vec<Key>, (Position, RecvStream)>;

impl Client {
    pub(crate) fn new(net: Net, host: PublicKey) -> Self {
        Self { net, host, pages: Arc::default(), position: Arc::default() }
    }

    // r[log.order]
    /// Notes the position of a reply, or returns an error if it is before `start`: a process that was
    /// replaced can still answer.
    async fn observe(&self, position: Position, start: Position) -> io::Result<()> {
        if position < start {
            return Err(io::Error::other("the reply is from an earlier state of the log"));
        }
        let mut last = self.position.lock().await;
        *last = position.max(*last);
        Ok(())
    }
}

impl Log for Client {
    fn ordered(&self) -> Self {
        self.clone()
    }

    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        retry(|| async {
            // The events after a position are the same in every state.
            let start = if after.is_none() { *self.position.lock().await } else { 0.into() };
            let open = self.pages.lock().await.remove(prefixes);
            let mut from = match open.filter(|(position, _)| Some(*position) == after) {
                Some((_, from)) => from,
                None => self.net.call(self.host, &Call::Read(prefixes.to_vec(), after)).await?.1,
            };
            let page: Page = wire::receive(&mut from).await?;
            self.observe(page.position, start).await?;
            if after.is_some() {
                self.pages.lock().await.insert(prefixes.to_vec(), (page.position, from));
            }
            Ok(page)
        })
        .await
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        // The position of a batch that has events is that of its last one.
        let is_read = batch.events.is_empty();
        let call = Call::Append(batch);
        retry(|| async {
            let start = if is_read { *self.position.lock().await } else { 0.into() };
            let result = wire::receive(&mut self.net.call(self.host, &call).await?.1).await?;
            if let Ok(position) = result {
                self.observe(position, start).await?;
            }
            Ok(result)
        })
        .await
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        let file = tempfile::tempfile()?;
        tokio::io::copy(&mut pin!(contents), &mut File::from_std(file.try_clone()?)).await?;
        Ok(retry(|| async {
            let mut file = File::from_std(file.try_clone()?);
            file.rewind().await?;
            let (mut to, mut from) = self.net.call(self.host, &Call::Store).await?;
            wire::send_blob(&mut to, file).await?;
            wire::receive(&mut from).await
        })
        .await)
    }

    async fn load(&self, digest: Digest, offset: u64) -> Option<impl AsyncRead + Send> {
        retry(|| async {
            let (_to, mut from) = self.net.call(self.host, &Call::Load(digest, offset)).await?;
            if !wire::receive(&mut from).await? {
                return Ok(None);
            }
            let mut file = File::from_std(tempfile::tempfile()?);
            let mut hasher = blake3::Hasher::new();
            let contents = InspectReader::new(wire::receive_blob(from), |part| {
                hasher.update(part);
            });
            tokio::io::copy(&mut pin!(contents), &mut file).await?;
            if offset == 0 && Digest::from(hasher.finalize()) != digest {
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
