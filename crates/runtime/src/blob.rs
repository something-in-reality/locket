//! The interface `locket:log/blob`, and the contents of blobs as streams.

use std::{
    io::{
        self,
        ErrorKind::{InvalidData, NotFound},
    },
    pin::{Pin, pin},
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};

use async_stream::try_stream;
use bytes::Bytes;
use futures::{Stream, StreamExt as _, TryStreamExt as _, future::BoxFuture, stream};
use locket_core::{Blob, Digest, Log};
use tokio::{
    io::AsyncReadExt as _,
    sync::{mpsc, oneshot},
    time::sleep,
};
use tokio_util::{io::StreamReader as StreamToRead, task::AbortOnDropHandle};
use wasmtime::{
    Result, StoreContextMut,
    component::{
        ComponentType, Destination, Lift, Linker, Lower, Source, StreamConsumer, StreamProducer,
        StreamReader, StreamResult,
    },
};

use crate::{
    call::State,
    operations::{NOW, Operations},
};

/// The size of the parts of a stream.
const PART: usize = 64 << 10;

/// A [`Blob`] as a component has it.
#[derive(ComponentType, Lift, Lower)]
#[component(record)]
struct Named {
    digest: String,
    size: u64,
}

/// Defines the functions `store` and `load`.
pub(crate) fn add_to_linker<L: Log + 'static>(linker: &mut Linker<State<L>>) -> Result<()> {
    let mut instance = linker.instance("locket:log/blob@0.7.0")?;
    instance.func_wrap_concurrent("store", |store, (contents,): (StreamReader<u8>,)| {
        Box::pin(async move {
            let (parts, mut stored) = mpsc::channel(1);
            let (open, closed) = oneshot::channel();
            let (task, operations) = store.with(|mut store| {
                let State { transaction, operations, .. } = store.data_mut();
                let (transaction, operations) = (Arc::clone(transaction), operations.clone());
                let writer =
                    Writer { parts, sent: None, operations: operations.clone(), _open: open };
                contents.pipe(&mut store, writer)?;
                let contents = stream::poll_fn(move |context| stored.poll_recv(context)).map(Ok);
                let task = async move { self::store(&*transaction.log, contents).await };
                Ok::<_, wasmtime::Error>((AbortOnDropHandle::new(tokio::spawn(task)), operations))
            })?;
            // The component has ended the stream.
            let _ = closed.await;
            let stored = async { task.await.map_err(io::Error::other)? };
            let Blob { digest, size } = operations.start(NOW, repeat(stored)).await?;
            Ok((Named { digest: digest.to_string(), size },))
        })
    })?;
    instance.func_wrap("load", |mut store, (blob, offset): (Named, u64)| {
        let State { transaction, operations, .. } = store.data_mut();
        let contents = load(Arc::clone(&transaction.log), blob.digest.parse()?, offset);
        let state = (Box::pin(contents), operations.clone());
        let parts = stream::unfold(state, async |(mut contents, operations)| {
            let next = async move {
                let part = repeat(contents.try_next()).await?;
                Some((part, contents))
            };
            let (part, contents) = operations.start(NOW, next).await;
            Some((part.transpose()?, (contents, operations)))
        });
        Ok((StreamReader::new(store, Reader(Box::pin(parts)))?,))
    })
}

/// Returns the result of an access to a blob, also if the blob is missing or damaged. If the storage
/// has failed, the call begins again.
async fn repeat<T>(result: impl Future<Output = io::Result<T>>) -> Option<Result<T>> {
    match result.await {
        Ok(value) => Some(Ok(value)),
        Err(error) if matches!(error.kind(), NotFound | InvalidData) => Some(Err(error.into())),
        Err(error) => {
            tracing::error!("a blob can't be transferred: {error}");
            sleep(Duration::from_secs(1)).await;
            None
        }
    }
}

/// Stores contents.
pub(crate) async fn store(
    log: &impl Log,
    contents: impl Stream<Item = io::Result<Bytes>> + Send,
) -> io::Result<Blob> {
    let mut size = 0;
    let contents = contents.inspect_ok(|part| size += part.len() as u64);
    let digest = log.store(StreamToRead::new(pin!(contents))).await?;
    Ok(Blob { digest, size })
}

// r[app.repeatable]
/// Returns the contents of a blob from `offset` on, in parts of the size [`PART`].
pub(crate) fn load(
    log: Arc<impl Log + 'static>,
    digest: Digest,
    offset: u64,
) -> impl Stream<Item = io::Result<Bytes>> + Send {
    try_stream! {
        let missing = || {
            let message = format!("the log has no blob {digest}");
            io::Error::new(NotFound, message)
        };
        let contents = log.load(digest, offset).await.ok_or_else(missing)?;
        let mut contents = pin!(contents);
        loop {
            let mut part = Vec::with_capacity(PART);
            (&mut contents).take(PART as u64).read_to_end(&mut part).await?;
            if part.is_empty() {
                break;
            }
            yield part.into();
        }
    }
}

/// The stream that `load` returns.
struct Reader(Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>>);

impl<L: Log + 'static> StreamProducer<State<L>> for Reader {
    type Item = u8;
    type Buffer = Bytes;

    fn poll_produce(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        _: StoreContextMut<'_, State<L>>,
        mut destination: Destination<'_, u8, Bytes>,
        _: bool,
    ) -> Poll<Result<StreamResult>> {
        let Some(part) = ready!(self.0.poll_next_unpin(context)) else {
            return Poll::Ready(Ok(StreamResult::Dropped));
        };
        destination.set_buffer(part?);
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

/// The stream that `store` receives.
struct Writer {
    parts: mpsc::Sender<Bytes>,
    /// The operation that sends a part.
    sent: Option<BoxFuture<'static, ()>>,
    operations: Operations,
    /// Closed when the component has ended the stream.
    _open: oneshot::Sender<()>,
}

impl<L: Log + 'static> StreamConsumer<State<L>> for Writer {
    type Item = u8;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        mut store: StoreContextMut<'_, State<L>>,
        mut source: Source<'_, u8>,
        _: bool,
    ) -> Poll<Result<StreamResult>> {
        let Self { parts, sent, operations, .. } = &mut *self;
        if sent.is_none() {
            let mut part = Vec::with_capacity(source.remaining(&mut store)?.min(PART));
            source.read(&mut store, &mut part)?;
            let parts = parts.clone();
            let send = async move {
                // If the storage has failed, the result of `store` is the error.
                let _ = parts.send(part.into()).await;
                Some(())
            };
            *sent = Some(Box::pin(operations.start(NOW, send)));
        }
        if let Some(sent) = sent {
            ready!(sent.as_mut().poll(context));
        }
        *sent = None;
        Poll::Ready(Ok(StreamResult::Completed))
    }
}
