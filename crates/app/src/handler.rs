//! An app handed a record of one of its inputs: the values of its call, the blobs it reads and
//! adds, and the records it appends to its own topics, which the host takes as WIT values and
//! writes as their WAVE text.

use std::collections::BTreeSet;
use std::pin::Pin;
use std::task::{self, Poll};
use std::{fmt, io};

use bytes::{Bytes, BytesMut};
use identity::EndpointId;
use iroh_blobs::api::TempTag;
use iroh_blobs::api::blobs::BlobReader;
use iroh_blobs::{Hash, HashAndFormat};
use protocol::app::Entry;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc;
use tokio_util::sync::PollSender;
use wasmtime::AsContextMut as _;
use wasmtime::StoreContextMut;
use wasmtime::component::types::Type;
use wasmtime::component::wasm_wave;
use wasmtime::component::{
    Accessor, Destination, HasSelf, Source, StreamConsumer, StreamProducer, StreamReader,
    StreamResult, Val,
};

use crate::runtime::Host;

/// The most bytes a read of a blob moves into an app's buffer at once.
const CHUNK: usize = 64 * 1024;

/// The bindings of `locket:app`.
pub(crate) mod bindings {
    wasmtime::component::bindgen!({
        path: "template/wit/deps/locket-app",
        world: "locket:app/app",
        imports: {
            "locket:app/blobs.read": store | trappable,
            "locket:app/blobs.add": store | trappable,
            default: trappable,
        },
        require_store_data_send: true,
    });
}

use bindings::locket::app::{blobs, types};

/// What a call reaches beyond the handed record: the host's blob store, and the hosts that serve a
/// blob the store lacks.
#[derive(Clone)]
pub struct Context {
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

/// A record an app appends to its own topic `name`, the log's `<app>/<name>`.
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
    /// Handled: the records the app appended, in its order, each naming only blobs the handed
    /// record named or the app added, and the blobs the app added, held in the store until the
    /// tags are dropped.
    Done {
        /// The records.
        outputs: Vec<Output>,
        /// The blobs the app added.
        added: Vec<TempTag>,
    },
    /// To be handed again later, with why.
    Retry(String),
    /// Refused for good, with why.
    Reject(String),
}

/// A record an app appends that the host refuses.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Answer {
    /// A record names a blob the handed record did not name and the app did not add.
    #[error("appended a record naming blob `{blob}`, not named by the call")]
    Blob {
        /// The blob.
        blob: Hash,
    },
    /// A blob of a record is not 32 bytes.
    #[error("appended a record naming a blob of {length} bytes, not a hash")]
    Hash {
        /// Its length.
        length: usize,
    },
    /// A record's value holds what WAVE does not write: a resource, a stream or a future.
    #[error("appended a record to `{name}` whose value WAVE does not write")]
    Value {
        /// The topic's name.
        name: String,
        /// Why WAVE refused it.
        #[source]
        source: wasm_wave::writer::WriterError,
    },
}

/// One call of an app's handler: its context, the blobs it may read, those it added, and the
/// records it appended.
pub(crate) struct Call {
    context: Context,
    named: BTreeSet<Hash>,
    added: Vec<TempTag>,
    outputs: Vec<Output>,
}

impl Call {
    /// Returns the call handed `entry`, which names the blobs it may read first.
    pub(crate) fn new(context: Context, entry: &Entry) -> Call {
        Call {
            context,
            named: entry.blobs.iter().copied().collect(),
            added: Vec::new(),
            outputs: Vec::new(),
        }
    }

    /// Returns what the app answered, `result` of its `handle`, as the host takes it.
    pub(crate) fn answer(self, result: &Val) -> Option<Handled> {
        let Val::Result(result) = result else {
            return None;
        };
        let refusal = match result {
            Ok(None) => {
                return Some(Handled::Done {
                    outputs: self.outputs,
                    added: self.added,
                });
            }
            Err(Some(refusal)) => refusal,
            Ok(Some(_)) | Err(None) => return None,
        };
        match &**refusal {
            Val::Variant(case, Some(why)) => match (case.as_str(), &**why) {
                ("retry", Val::String(why)) => Some(Handled::Retry(why.clone())),
                ("reject", Val::String(why)) => Some(Handled::Reject(why.clone())),
                _ => None,
            },
            _ => None,
        }
    }

    /// Appends the record `params` of `handle` hold to the app's topic `name`, unless it names a
    /// blob outside the call.
    fn append(&mut self, name: &str, params: &[Val]) -> Result<(), Answer> {
        self.outputs.push(output(&self.named, name, params)?);
        Ok(())
    }
}

/// Returns the record `params` of `handle` hold for the app's topic `name`, unless it names a
/// blob outside `named`.
fn output(named: &BTreeSet<Hash>, name: &str, params: &[Val]) -> Result<Output, Answer> {
    let entry = entry(name, params)?;
    if let Some(blob) = entry.blobs.iter().find(|blob| !named.contains(*blob)) {
        return Err(Answer::Blob { blob: *blob });
    }
    Ok(Output {
        name: name.to_owned(),
        entry,
    })
}

/// Returns the entry of a topic's `handle` called with `params`, `name`'s: its key, its value's
/// WAVE text, and its blobs.
fn entry(name: &str, params: &[Val]) -> Result<Entry, Answer> {
    let [Val::List(key), Val::Option(value), Val::List(blobs)] = params else {
        unreachable!("the topic's shape is checked at load");
    };
    let value = value.as_deref().map(wasm_wave::to_string).transpose();
    let value = value.map_err(|source| Answer::Value {
        name: name.to_owned(),
        source,
    })?;
    let blobs = blobs.iter().map(|blob| {
        let bytes = match blob {
            Val::Record(fields) => match fields.as_slice() {
                [(_, Val::List(hash))] => bytes(hash),
                _ => unreachable!("the topic's shape is checked at load"),
            },
            _ => unreachable!("the topic's shape is checked at load"),
        };
        hash(bytes).map_err(|length| Answer::Hash { length })
    });
    Ok(Entry {
        key: bytes(key),
        value,
        blobs: blobs.collect::<Result<_, _>>()?,
    })
}

/// Returns the bytes of `list`, a `list<u8>`.
fn bytes(list: &[Val]) -> Vec<u8> {
    let byte = |value: &Val| match value {
        Val::U8(byte) => *byte,
        _ => unreachable!("the topic's shape is checked at load"),
    };
    list.iter().map(byte).collect()
}

/// Returns `bytes` as a `list<u8>`.
fn list(bytes: &[u8]) -> Val {
    Val::List(bytes.iter().copied().map(Val::U8).collect())
}

/// Returns the `blob` record of the hash `hash`.
fn blob(hash: &[u8]) -> Val {
    Val::Record(vec![("hash".to_owned(), list(hash))])
}

/// Returns the hash whose bytes are `bytes`, or their length if it is other than 32.
fn hash(bytes: Vec<u8>) -> Result<Hash, usize> {
    let length = bytes.len();
    let bytes = <[u8; 32]>::try_from(bytes).map_err(|_| length)?;
    Ok(Hash::from_bytes(bytes))
}

/// Returns the values `handle` is called with for `entry`, its value parsed from WAVE text as
/// `value`, the type of the topic's values the app takes.
///
/// # Errors
///
/// The value's text not being a value of `value`.
pub(crate) fn params(
    entry: &Entry,
    value: &Type,
) -> Result<[Val; 3], wasm_wave::parser::ParserError> {
    let parsed = entry
        .value
        .as_deref()
        .map(|text| wasm_wave::from_str::<Val>(value, text));
    let parsed = parsed.transpose()?.map(Box::new);
    let blobs = entry.blobs.iter().map(|hash| blob(hash.as_bytes()));
    Ok([
        list(&entry.key),
        Val::Option(parsed),
        Val::List(blobs.collect()),
    ])
}

/// The future of a host function's call, borrowing its accessor and values for `'a`.
type Called<'a> = Pin<Box<dyn Future<Output = wasmtime::Result<()>> + Send + 'a>>;

/// Returns a host function appending the record its call holds to the app's topic `name`.
pub(crate) fn appender(
    name: String,
) -> impl for<'a> Fn(
    &'a Accessor<Host>,
    wasmtime::component::types::ComponentFunc,
    &'a [Val],
    &'a mut [Val],
) -> Called<'a>
+ Send
+ Sync
+ 'static {
    move |accessor, _, params, results| {
        let name = name.clone();
        Box::pin(async move {
            accessor.with(|mut access| -> wasmtime::Result<()> {
                let call = access.get().call.as_mut().ok_or_else(outside)?;
                call.append(&name, params)?;
                Ok(())
            })?;
            results[0] = Val::Result(Ok(None));
            Ok(())
        })
    }
}

/// Returns `hash` as the app's bindings carry it.
fn blob_of(hash: Hash) -> types::Blob {
    types::Blob {
        hash: hash.as_bytes().to_vec(),
    }
}

/// The trap of an instance importing `locket:app` or a topic outside a call of its handler.
fn outside() -> wasmtime::Error {
    wasmtime::Error::msg("`locket:app` unavailable outside a record")
}

impl types::Host for Host {}

impl blobs::Host for Host {}

impl<U> blobs::HostWithStore<U> for HasSelf<Host> {
    /// Returns a stream of the bytes of a blob the call names, fetched first from the context's
    /// providers where the store lacks it, and held until the stream drops.
    async fn read(
        accessor: &Accessor<U, Self>,
        blob: types::Blob,
    ) -> wasmtime::Result<Result<StreamReader<u8>, blobs::Refused>> {
        let Ok(hash) = hash(blob.hash) else {
            return Ok(Err(blobs::Refused::Unnamed));
        };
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

    /// Returns the values of a topic's `handle` of `key`, holding the string `value` and naming
    /// the blobs of `blobs`' bytes.
    fn call(key: &[u8], value: Option<&str>, blobs: &[Vec<u8>]) -> [Val; 3] {
        [
            list(key),
            Val::Option(value.map(|value| Box::new(Val::String(value.to_owned())))),
            Val::List(blobs.iter().map(|hash| blob(hash)).collect()),
        ]
    }

    // A record's value is its WAVE text, and it may name a blob the call named and nothing else.
    #[test]
    fn records_name_only_what_the_call_named() {
        let named = Hash::from_bytes([1; 32]);
        let call_named = BTreeSet::from([named]);
        let page = call(b"page", Some("a \"page\""), &[named.as_bytes().to_vec()]);
        let kept = output(&call_named, "pages", &page).expect("a named blob");
        assert_eq!(kept.name, "pages");
        assert_eq!(kept.entry.key, b"page");
        assert_eq!(kept.entry.value.as_deref(), Some(r#""a \"page\"""#));
        assert_eq!(kept.entry.blobs, [named]);

        let forged = Hash::from_bytes([2; 32]);
        let refused = output(
            &call_named,
            "pages",
            &call(b"page", None, &[forged.as_bytes().to_vec()]),
        );
        assert!(matches!(refused, Err(Answer::Blob { blob }) if blob == forged));
        let refused = output(&call_named, "pages", &call(b"page", None, &[vec![1; 31]]));
        assert!(matches!(refused, Err(Answer::Hash { length: 31 })));
    }
}
