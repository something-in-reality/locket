//! The `locket:app` world: an app handed the log's records, reading its state and the locket's
//! blobs, and answering with the entries to append.

use std::collections::BTreeSet;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{self, Poll};
use std::{fmt, io};

use bytes::{Bytes, BytesMut};
use identity::{EndpointId, Name};
use iroh_blobs::api::TempTag;
use iroh_blobs::api::blobs::BlobReader;
use iroh_blobs::{Hash, HashAndFormat};
use log::Record;
use protocol::app::Entry;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc;
use tokio_util::sync::PollSender;
use wasmtime::AsContextMut as _;
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, Destination, HasSelf, Source, StreamConsumer, StreamProducer, StreamReader,
    StreamResult,
};

use crate::runtime::Host;

/// The most bytes a read of a blob moves into an app's buffer at once.
const CHUNK: usize = 64 * 1024;

/// The bindings of `wit/app.wit`.
pub(crate) mod bindings {
    wasmtime::component::bindgen!({
        path: "template/wit",
        world: "locket:app/app",
        imports: {
            "locket:app/blobs.read": store | trappable,
            "locket:app/blobs.add": store | trappable,
            default: trappable,
        },
        exports: { default: async | store },
        require_store_data_send: true,
    });
}

use bindings::locket::app::{blobs, state, types};

/// The newest entry of each key of an app's own topics, as the host has folded them.
pub trait State: Send + Sync {
    /// Returns the newest entry of `key` on `topic`, unless it deletes the key.
    fn get(&self, topic: &str, key: &[u8]) -> Option<Record<Entry>>;
}

/// What a call reaches beyond the handed record: the app's state, the host's blob store, and the
/// hosts that serve a blob the store lacks.
#[derive(Clone)]
pub struct Context {
    /// The app's state.
    pub state: Arc<dyn State>,
    /// The host's blob store, which a blob the app adds goes to.
    pub store: object::Store,
    /// The hosts a blob the store lacks is fetched from, in order.
    pub providers: Vec<EndpointId>,
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("providers", &self.providers)
            .finish_non_exhaustive()
    }
}

/// An entry an app answers with, for its own topic `name`, the log's `<app>/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The topic's name under the app.
    pub name: String,
    /// The entry.
    pub entry: Entry,
}

/// What became of a handed record.
#[derive(Debug)]
pub enum Handled {
    /// Handled: the entries to append, each naming only blobs the call's records named or the app
    /// added, and the blobs the app added, held in the store until the tags are dropped.
    Done {
        /// The entries, in the app's order.
        outputs: Vec<Output>,
        /// The blobs the app added.
        added: Vec<TempTag>,
    },
    /// To be handed again later, with why.
    Retry(String),
    /// Refused for good, with why.
    Reject(String),
}

/// What an app answered that the host refuses.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Answer {
    /// An output's name is empty or holds a `/`.
    #[error("answered with unknown topic `{name}`")]
    Topic {
        /// The name.
        name: String,
    },
    /// An output names a blob no record of the call named and the app did not add.
    #[error("answered with blob `{blob}` not named by the call")]
    Blob {
        /// The blob.
        blob: Hash,
    },
    /// A blob of an output is not 32 bytes.
    #[error("answered with a blob of {length} bytes, not a hash")]
    Hash {
        /// Its length.
        length: usize,
    },
}

/// One call of an app's handler: its context and the blobs it may read.
pub(crate) struct Call {
    app: Name,
    context: Context,
    named: BTreeSet<Hash>,
    added: Vec<TempTag>,
}

impl Call {
    /// Returns the call of `app` handed `entry`, which names the blobs it may read first.
    pub(crate) fn new(app: Name, context: Context, entry: &Entry) -> Call {
        Call {
            app,
            context,
            named: entry.blobs.iter().copied().collect(),
            added: Vec::new(),
        }
    }

    /// Returns what the app answered as the host takes it, and the blobs it added.
    pub(crate) fn answer(self, handled: types::Handled) -> Result<Handled, Answer> {
        Ok(match handled {
            types::Handled::Done(outputs) => Handled::Done {
                outputs: checked(&self.named, outputs)?,
                added: self.added,
            },
            types::Handled::Retry(why) => Handled::Retry(why),
            types::Handled::Reject(why) => Handled::Reject(why),
        })
    }
}

/// Returns `outputs` as the host appends them, unless one names a topic that is no name or a blob
/// outside `named`.
fn checked(named: &BTreeSet<Hash>, outputs: Vec<types::Output>) -> Result<Vec<Output>, Answer> {
    let output = |output: types::Output| {
        let entry = entry(output.entry)?;
        if output.name.is_empty() || protocol::app::is_app_topic(&output.name) {
            return Err(Answer::Topic { name: output.name });
        }
        if let Some(blob) = entry.blobs.iter().find(|blob| !named.contains(*blob)) {
            return Err(Answer::Blob { blob: *blob });
        }
        Ok(Output {
            name: output.name,
            entry,
        })
    };
    outputs.into_iter().map(output).collect()
}

/// Returns `entry` as the app's bindings carry it.
pub(crate) fn handed(topic: &str, record: &Record<Entry>) -> types::Handed {
    let entry = &record.payload;
    types::Handed {
        topic: topic.to_owned(),
        offset: u64::from(record.offset),
        entry: types::Entry {
            key: entry.key.clone(),
            value: entry.value.clone(),
            blobs: entry.blobs.iter().map(|blob| blob_of(*blob)).collect(),
        },
    }
}

/// Returns the entry the app's bindings carry.
fn entry(entry: types::Entry) -> Result<Entry, Answer> {
    let blobs = entry.blobs.into_iter().map(|blob| {
        let length = blob.hash.len();
        let bytes = <[u8; 32]>::try_from(blob.hash).map_err(|_| Answer::Hash { length })?;
        Ok(Hash::from_bytes(bytes))
    });
    Ok(Entry {
        key: entry.key,
        value: entry.value,
        blobs: blobs.collect::<Result<_, _>>()?,
    })
}

/// Returns `hash` as the app's bindings carry it.
fn blob_of(hash: Hash) -> types::Blob {
    types::Blob {
        hash: hash.as_bytes().to_vec(),
    }
}

/// The trap of an instance importing `locket:app` outside a call of its handler.
fn outside() -> wasmtime::Error {
    wasmtime::Error::msg("`locket:app` unavailable outside a record")
}

impl types::Host for Host {}

impl state::Host for Host {
    /// Returns the newest entry of `key` on the app's topic `name`, and lets the call read its
    /// blobs.
    fn get(&mut self, name: String, key: Vec<u8>) -> wasmtime::Result<Option<types::Handed>> {
        let call = self.call.as_mut().ok_or_else(outside)?;
        let topic = protocol::app::topic(&call.app, &name);
        let Some(record) = call.context.state.get(&topic, &key) else {
            return Ok(None);
        };
        call.named.extend(record.payload.blobs.iter().copied());
        Ok(Some(handed(&topic, &record)))
    }
}

impl blobs::Host for Host {}

impl<U> blobs::HostWithStore<U> for HasSelf<Host> {
    /// Returns a stream of the bytes of a blob the call names, fetched first from the context's
    /// providers where the store lacks it, and held until the stream drops.
    async fn read(
        accessor: &Accessor<U, Self>,
        blob: types::Blob,
    ) -> wasmtime::Result<Result<StreamReader<u8>, blobs::Refused>> {
        let Ok(bytes) = <[u8; 32]>::try_from(blob.hash) else {
            return Ok(Err(blobs::Refused::Unnamed));
        };
        let hash = Hash::from_bytes(bytes);
        let (named, context) = accessor.with(|mut access| -> wasmtime::Result<_> {
            let call = access.get().call.as_mut().ok_or_else(outside)?;
            Ok((call.named.contains(&hash), call.context.clone()))
        })?;
        if !named {
            return Ok(Err(blobs::Refused::Unnamed));
        }
        let held = context
            .store
            .hold(HashAndFormat::raw(hash), context.providers);
        let Ok(held) = held.await else {
            return Ok(Err(blobs::Refused::Unavailable));
        };
        let reader = Reader(context.store.blobs().reader(hash), held);
        let stream = accessor.with(|mut access| StreamReader::new(&mut access, reader))?;
        Ok(Ok(stream))
    }

    /// Adds the bytes of `data` to the store as they arrive, and returns their blob, held until
    /// the host drops the call's answer.
    async fn add(
        accessor: &Accessor<U, Self>,
        data: StreamReader<u8>,
    ) -> wasmtime::Result<types::Blob> {
        let (sender, mut chunks) = mpsc::channel(1);
        let store = accessor.with(|mut access| -> wasmtime::Result<_> {
            let store = access
                .get()
                .call
                .as_ref()
                .ok_or_else(outside)?
                .context
                .store
                .clone();
            data.pipe(&mut access, Writer(PollSender::new(sender)))?;
            Ok(store)
        })?;
        let chunks = futures_util::stream::poll_fn(move |cx| chunks.poll_recv(cx));
        let tag = store.add_stream(chunks).await.temp_tag().await?;
        let hash = tag.hash();
        accessor.with(|mut access| -> wasmtime::Result<_> {
            let call = access.get().call.as_mut().ok_or_else(outside)?;
            call.named.insert(hash);
            call.added.push(tag);
            Ok(blob_of(hash))
        })
    }
}

/// A blob's bytes, as an app reads them: each read fills what the app's buffer holds; the blob is
/// held while it is read.
struct Reader(
    BlobReader,
    #[expect(dead_code, reason = "held until the reader drops")] TempTag,
);

impl<D> StreamProducer<D> for Reader {
    type Item = u8;
    type Buffer = BytesMut;

    fn poll_produce<'a>(
        self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        mut store: StoreContextMut<'a, D>,
        destination: Destination<'a, u8, BytesMut>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        match destination.remaining(store.as_context_mut()) {
            Ok(Some(0)) => return Poll::Ready(Ok(StreamResult::Completed)),
            Ok(_) => {}
            Err(error) => return Poll::Ready(Err(error)),
        }
        let mut destination = destination.as_direct(store, CHUNK);
        let remaining = match destination.remaining() {
            Ok(remaining) => remaining,
            Err(error) => return Poll::Ready(Err(error)),
        };
        let mut buffer = ReadBuf::new(remaining);
        match Pin::new(&mut self.get_mut().0).poll_read(cx, &mut buffer) {
            Poll::Ready(Ok(())) if buffer.filled().is_empty() => {
                Poll::Ready(Ok(StreamResult::Dropped))
            }
            Poll::Ready(Ok(())) => {
                let read = buffer.filled().len();
                destination.mark_written(read);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error.into())),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The bytes an app writes to a blob it adds, sent on to the store a chunk at a time.
struct Writer(PollSender<io::Result<Bytes>>);

impl<D> StreamConsumer<D> for Writer {
    type Item = u8;

    fn poll_consume(
        self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        store: StoreContextMut<'_, D>,
        source: Source<'_, u8>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let sender = &mut self.get_mut().0;
        match sender.poll_reserve(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(_)) => return Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => return Poll::Pending,
        }
        let mut source = source.as_direct(store);
        let chunk = match source.remaining() {
            Ok(remaining) => Bytes::copy_from_slice(remaining),
            Err(error) => return Poll::Ready(Err(error)),
        };
        source.mark_read(chunk.len());
        if chunk.is_empty() {
            sender.abort_send();
        } else if sender.send_item(Ok(chunk)).is_err() {
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the output of `name` naming the blobs of `blobs`' bytes.
    fn output(name: &str, blobs: &[Vec<u8>]) -> types::Output {
        types::Output {
            name: name.to_owned(),
            entry: types::Entry {
                key: b"key".to_vec(),
                value: Some(b"value".to_vec()),
                blobs: blobs
                    .iter()
                    .map(|hash| types::Blob { hash: hash.clone() })
                    .collect(),
            },
        }
    }

    // An output may name a blob the call named and nothing else, and only a topic's name: not
    // empty, and no `/`, which would name another app's topic.
    #[test]
    fn outputs_name_only_what_the_call_named() {
        let named = Hash::from_bytes([1; 32]);
        let call = BTreeSet::from([named]);
        let kept = checked(&call, vec![output("pages", &[named.as_bytes().to_vec()])]);
        let kept = kept.expect("a named blob");
        assert_eq!(kept[0].name, "pages");
        assert_eq!(kept[0].entry.blobs, [named]);

        let forged = Hash::from_bytes([2; 32]);
        let refused = checked(&call, vec![output("pages", &[forged.as_bytes().to_vec()])]);
        assert!(matches!(refused, Err(Answer::Blob { blob }) if blob == forged));
        let refused = checked(&call, vec![output("pages", &[vec![1; 31]])]);
        assert!(matches!(refused, Err(Answer::Hash { length: 31 })));
        for name in ["", "other/pages"] {
            let refused = checked(&call, vec![output(name, &[])]);
            assert!(matches!(refused, Err(Answer::Topic { .. })), "{name}");
        }
    }
}
