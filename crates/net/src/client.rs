use std::{
    collections::{HashMap, VecDeque},
    io,
    pin::pin,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use iroh::endpoint::Connection;
use locket_core::{AppendError, Batch, Digest, Key, Log, Page, Position, PublicKey};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncSeekExt},
    sync::{mpsc, oneshot},
    time::sleep,
};
use tokio_util::io::InspectReader;

use crate::{
    Net,
    wire::{self, Call, Reader, Writer},
};

/// The log of another host.
pub(crate) struct Client {
    host: Arc<Host>,
    batches: mpsc::UnboundedSender<Waiting>,
    /// For the prefixes of a `read` with a position: the position of the last page, and the stream
    /// on which the next one arrives.
    pages: Mutex<HashMap<Vec<Key>, (Position, Reader)>>,
}

/// A batch, and the caller that waits for the answer.
type Waiting = (Batch, oneshot::Sender<Result<Position, AppendError>>);

struct Host {
    net: Net,
    id: PublicKey,
    connection: tokio::sync::Mutex<Option<Connection>>,
}

impl Client {
    pub(crate) fn new(net: Net, id: PublicKey) -> Self {
        let host = Arc::new(Host { net, id, connection: tokio::sync::Mutex::default() });
        let (batches, waiting) = mpsc::unbounded_channel();
        tokio::spawn(append(Arc::clone(&host), waiting));
        Self { host, batches, pages: Mutex::default() }
    }

    fn pages(&self) -> std::sync::MutexGuard<'_, HashMap<Vec<Key>, (Position, Reader)>> {
        self.pages.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Log for Client {
    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        retry(|| async {
            let open =
                self.pages().remove(prefixes).filter(|(position, _)| Some(*position) == after);
            let mut from = match open {
                Some((_, from)) => from,
                None => self.host.call(&Call::Read(prefixes.to_vec(), after)).await?.1,
            };
            let page: Page = wire::receive(&mut from).await?;
            if after.is_some() {
                self.pages().insert(prefixes.to_vec(), (page.position, from));
            }
            Ok(page)
        })
        .await
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        let (caller, answer) = oneshot::channel();
        self.batches.send((batch, caller)).expect("the task runs as long as the client");
        answer.await.expect("the task answers every batch")
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        let file = tempfile::tempfile()?;
        tokio::io::copy(&mut pin!(contents), &mut File::from_std(file.try_clone()?)).await?;
        Ok(retry(|| async {
            let mut file = File::from_std(file.try_clone()?);
            file.rewind().await?;
            let (mut to, mut from) = self.host.call(&Call::Store).await?;
            wire::send_blob(&mut to, file).await?;
            wire::receive(&mut from).await
        })
        .await)
    }

    async fn load(&self, digest: Digest) -> Option<impl AsyncRead + Send> {
        retry(|| async {
            let (_to, mut from) = self.host.call(&Call::Load(digest)).await?;
            if !wire::receive(&mut from).await? {
                return Ok(None);
            }
            let (mut file, mut hasher) =
                (File::from_std(tempfile::tempfile()?), blake3::Hasher::new());
            let contents = InspectReader::new(wire::receive_blob(from), |part| {
                hasher.update(part);
            });
            tokio::io::copy(&mut pin!(contents), &mut file).await?;
            if Digest::from(hasher.finalize()) != digest {
                return Err(io::Error::other(format!(
                    "the log returned other contents for {digest}"
                )));
            }
            file.rewind().await?;
            Ok(Some(file))
        })
        .await
    }
}

impl Host {
    /// Opens a stream, on a new connection if there is none.
    async fn call(&self, call: &Call) -> io::Result<(Writer, Reader)> {
        let (to, from) = {
            let mut current = self.connection.lock().await;
            let connection = match current.take().filter(|it| it.close_reason().is_none()) {
                Some(connection) => connection,
                None => self.net.connect(self.id, wire::LOG).await?.0,
            };
            current.insert(connection).open_bi().await?
        };
        let (mut to, from) = wire::framed(to, from);
        wire::send(&mut to, call).await?;
        Ok((to, from))
    }
}

/// Appends the batches in their order until the [`Client`] is dropped.
async fn append(host: Arc<Host>, mut batches: mpsc::UnboundedReceiver<Waiting>) {
    let mut unanswered = VecDeque::new();
    while let Err(error) = append_on_stream(&host, &mut batches, &mut unanswered).await {
        unavailable(&error).await;
    }
}

/// Sends the unanswered batches and those that follow, and passes the answers to the callers.
async fn append_on_stream(
    host: &Host,
    batches: &mut mpsc::UnboundedReceiver<Waiting>,
    unanswered: &mut VecDeque<Waiting>,
) -> io::Result<()> {
    if unanswered.is_empty() {
        let Some(first) = batches.recv().await else { return Ok(()) };
        unanswered.push_back(first);
    }
    let (mut to, mut from) = host.call(&Call::Append).await?;
    for (batch, _) in &*unanswered {
        wire::send(&mut to, batch).await?;
    }
    loop {
        tokio::select! {
            next = batches.recv() => {
                let Some(next) = next else { return Ok(()) };
                wire::send(&mut to, &unanswered.push_back_mut(next).0).await?;
            }
            answer = wire::receive(&mut from) => {
                let answer = answer?;
                if let Some((_, caller)) = unanswered.pop_front() {
                    // The caller may have dropped its future.
                    let _ = caller.send(answer);
                }
            }
        }
    }
}

/// Repeats `operation` until it succeeds.
async fn retry<T, F: Future<Output = io::Result<T>>>(operation: impl Fn() -> F) -> T {
    loop {
        match operation().await {
            Ok(value) => return value,
            Err(error) => unavailable(&error).await,
        }
    }
}

async fn unavailable(error: &io::Error) {
    tracing::warn!("the log is unavailable: {error}");
    sleep(Duration::from_secs(1)).await;
}
