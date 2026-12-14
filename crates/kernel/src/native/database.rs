//! `locket:database`, linked into an instance that imports it: each call is made through the
//! instance's [`database::Client`], so its appends are authored by the component and its reads
//! admitted by the component's grants. Also [`Bridge`], what the native `database` needs from the
//! kernel.

use std::pin::Pin;
use std::sync::{Arc, OnceLock, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use http_body_util::BodyExt as _;
use object_store::client::{HttpError, HttpErrorKind, HttpRequest, HttpResponse, HttpResponseBody};
use schema::database::{Body, Hash, Item, Offset, Put, Record, Start};
use schema::{Error, Name, Principal, TopicName, native};
use tokio::sync::oneshot;
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, Destination, FutureReader, HasData, Linker, StreamProducer, StreamReader,
    StreamResult,
};
use wasmtime_wasi::HostWallClock;

use crate::bindings::component::types::Error as Failed;
use crate::inner::Inner;
use crate::signer::Signer;
use crate::state::State;
use crate::wire::Head;
use crate::{Message, pipe};

#[allow(
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    dead_code,
    clippy::all,
    reason = "bindgen generates the items and documents what the WIT documents"
)]
mod generated {
    wasmtime::component::bindgen!({
        path: [
            "../locket/wit/component.wit",
            "../locket/wit/deps/clocks.wit",
            "../locket/wit/database.wit",
        ],
        inline: "
            package local:database;

            world database {
                import locket:database/database@1.0.0;
            }
        ",
        imports: { default: trappable },
        with: { "locket:component/types@1.0.0": crate::bindings::component::types },
    });
}

use generated::locket::database::database as wit;

/// Defines `locket:database/database` in `linker`, backed by each importer's client.
///
/// # Errors
///
/// Returns wasmtime's error if `linker` already defines the interface.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    wit::add_to_linker::<State, Linked>(linker, |state: &mut State| &state.database)
}

/// `locket:database/database` as linked by bindgen, backed by the importer's client.
struct Linked;

impl HasData for Linked {
    type Data<'a> = &'a database::Client;
}

impl wit::Host for &database::Client {}

/// The return type of a function of `locket:database`.
type Answer<T> = wasmtime::Result<Result<T, Failed>>;

/// A body's bytes and the future of their end, as the WIT carries them.
type Contents = (StreamReader<u8>, FutureReader<Result<(), Failed>>);

impl<T> wit::HostWithStore<T> for Linked {
    async fn append(
        accessor: &Accessor<T, Self>,
        batch: Vec<wit::Put>,
    ) -> Answer<Result<u64, wit::Conflict>> {
        let client = accessor.with(|mut access| access.get().clone());
        let topics: Result<Vec<TopicName>, _> = batch.iter().map(|put| put.topic.parse()).collect();
        let topics = match topics {
            Ok(topics) => topics,
            Err(error) => {
                for (mut stream, mut end) in batch.into_iter().filter_map(|put| put.body) {
                    stream.close_with(accessor)?;
                    end.close_with(accessor)?;
                }
                return Ok(Err(Failed::from(Error::from(error))));
            }
        };
        let mut puts = Vec::with_capacity(batch.len());
        for (put, topic) in batch.into_iter().zip(topics) {
            let body = match put.body {
                Some((stream, end)) => Some(accessor.with(|mut store| {
                    let stream = stream.try_into_stream_any(&mut store)?;
                    let end = end.try_into_future_any(&mut store)?;
                    pipe::out_of(&mut store, stream, Some(end))
                })?),
                None => None,
            };
            puts.push(Put {
                topic,
                key: put.key,
                value: put.value,
                body,
                expected: put.expected.map(Offset::from),
            });
        }
        let appended = schema::database::Database::append(&client, puts).await;
        Ok(appended
            .map(|appended| {
                appended.map(u64::from).map_err(|conflict| wit::Conflict {
                    index: conflict.index,
                    newest: conflict.newest.into(),
                })
            })
            .map_err(|error| Failed::from(Error::from(error))))
    }

    async fn subscribe(
        accessor: &Accessor<T, Self>,
        topic: String,
        key: Option<String>,
        start: wit::Start,
    ) -> Answer<(StreamReader<wit::Item>, FutureReader<Result<(), Failed>>)> {
        let client = accessor.with(|mut access| access.get().clone());
        let topic = match topic.parse::<TopicName>() {
            Ok(topic) => topic,
            Err(error) => return Ok(Err(Failed::from(Error::from(error)))),
        };
        let start = match start {
            wit::Start::All => Start::All,
            wit::Start::Newest => Start::Newest,
        };
        let subscribed =
            schema::database::Database::subscribe(&client, &topic, key.as_deref(), start);
        let items = match subscribed.await {
            Ok(items) => items,
            Err(error) => return Ok(Err(Failed::from(Error::from(error)))),
        };
        let (end, ended) = oneshot::channel();
        accessor.with(|mut store| {
            let producer = Items {
                items,
                end: Some(end),
            };
            let items = StreamReader::new(&mut store, producer)?;
            let ended = async move {
                let unread = || Failed::Retry("the subscription was dropped before its end".into());
                Ok::<_, wasmtime::Error>(ended.await.unwrap_or_else(|_| Err(unread())))
            };
            let ended = FutureReader::new(&mut store, ended)?;
            Ok(Ok((items, ended)))
        })
    }

    async fn read(accessor: &Accessor<T, Self>, hash: Vec<u8>) -> Answer<Contents> {
        let client = accessor.with(|mut access| access.get().clone());
        let hash = match Hash::try_from(&hash[..]) {
            Ok(hash) => hash,
            Err(error) => return Ok(Err(Failed::from(Error::from(error)))),
        };
        let contents = match schema::database::Database::read(&client, &hash).await {
            Ok(contents) => contents,
            Err(error) => return Ok(Err(Failed::from(Error::from(error)))),
        };
        accessor.with(|mut store| {
            let (stream, end) = pipe::into(&mut store, contents, true)?;
            let end = end.expect("a read's stream has an end");
            Ok(Ok((
                stream.try_into_stream_reader()?,
                end.try_into_future_reader()?,
            )))
        })
    }
}

/// A subscription's items, as the stream of an instance produces them: each item, then the
/// subscription's end on `end`.
struct Items {
    items: database::Items,
    end: Option<oneshot::Sender<Result<(), Failed>>>,
}

impl Items {
    /// Sends `ended` and ends the stream.
    fn end(&mut self, ended: Result<(), Failed>) -> Poll<wasmtime::Result<StreamResult>> {
        if let Some(end) = self.end.take() {
            drop(end.send(ended));
        }
        Poll::Ready(Ok(StreamResult::Dropped))
    }
}

impl<D> StreamProducer<D> for Items {
    type Item = wit::Item;
    type Buffer = Option<wit::Item>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _: StoreContextMut<'a, D>,
        mut destination: Destination<'a, wit::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        match self.items.poll_next_unpin(cx) {
            Poll::Ready(Some(Ok(item))) => {
                destination.set_buffer(Some(item_of(item)));
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Some(Err(error))) => self.end(Err(Failed::from(Error::from(error)))),
            Poll::Ready(None) => self.end(Ok(())),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Returns `item` as the WIT carries it.
fn item_of(item: Item) -> wit::Item {
    let record = match item {
        Item::Bookmark(offset) => return wit::Item::Bookmark(offset.into()),
        Item::Event(record) => record,
    };
    let Record {
        offset,
        key,
        value,
        body,
        author,
        time,
        ..
    } = record;
    let author = match author {
        Principal::Component(placement) => wit::Principal::Component(wit::Placement {
            component: placement.component.to_string(),
            host: placement.host.to_string(),
        }),
        Principal::Operator => wit::Principal::Operator,
    };
    let time = wit::Instant {
        seconds: i64::try_from(time / 1000).unwrap_or(i64::MAX),
        nanoseconds: u32::try_from(time % 1000).expect("below a thousand") * 1_000_000,
    };
    wit::Item::Event(wit::Event {
        offset: offset.into(),
        key,
        value,
        body: body.map(|Body { hash, size }| wit::Body {
            hash: hash.0.to_vec(),
            size,
        }),
        author,
        time,
    })
}

/// A response's body, as the frames a task reads from the response `edge` returned.
struct Received(tokio::sync::mpsc::Receiver<Result<http_body::Frame<bytes::Bytes>, HttpError>>);

impl http_body::Body for Received {
    type Data = bytes::Bytes;
    type Error = HttpError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<bytes::Bytes>, HttpError>>> {
        self.0.poll_recv(cx)
    }
}

/// What the native `database` needs from the kernel: requests to `database` on other hosts, the
/// clock, the tokens of `database`, and requests to the internet through `edge`.
pub(crate) struct Bridge {
    /// The kernel, once it is created.
    pub(crate) inner: Arc<OnceLock<Weak<Inner>>>,
    pub(crate) signer: Signer,
}

impl database::Kernel for Bridge {
    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        let inner = self.inner.get().and_then(Weak::upgrade);
        let host = host.clone();
        Box::pin(async move {
            let inner = inner.ok_or_else(|| Error::Retry("kernel stopped".into()))?;
            let database = Name::from_static(native::DATABASE);
            let head = Head {
                sender: database.clone(),
                target: database,
                interface: schema::interface::PEER.to_owned(),
                function: function.to_owned(),
            };
            inner.send(head, Some(&host), message).await
        })
    }

    fn now(&self) -> Duration {
        HostWallClock::now(&self.signer.clock)
    }

    fn token(&self, audience: &str) -> schema::Result<String> {
        self.signer.token(audience)
    }

    fn http(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpResponse, HttpError>> {
        let inner = self.inner.get().and_then(Weak::upgrade);
        Box::pin(async move {
            let inner =
                inner.ok_or_else(|| failed(wasmtime_wasi_http::Error::DestinationUnavailable))?;
            let request = request.map(|body| {
                let body = body.map_err(|error| {
                    wasmtime_wasi_http::Error::InternalError(Some(error.to_string()))
                });
                body.boxed_unsync()
            });
            let response = inner.fetch(request).await.map_err(failed)?;
            let (parts, mut body) = response.into_parts();
            let (frames, received) = tokio::sync::mpsc::channel(4);
            tokio::spawn(async move {
                while let Some(frame) = body.frame().await {
                    if frames.send(frame.map_err(failed)).await.is_err() {
                        return;
                    }
                }
            });
            Ok(http::Response::from_parts(
                parts,
                HttpResponseBody::new(Received(received)),
            ))
        })
    }
}

/// Returns the error of a request that `edge` did not complete as the kind of error that
/// `object_store` decides retries by: a failed connection is retried, a request that timed out
/// is retried if it is idempotent, and no other failure is retried.
fn failed(error: wasmtime_wasi_http::Error) -> HttpError {
    use wasmtime_wasi_http::Error;

    let kind = match &error {
        Error::Connect(_)
        | Error::DnsTimeout
        | Error::DnsError { .. }
        | Error::DestinationUnavailable
        | Error::ConnectionRefused
        | Error::ConnectionTimeout => HttpErrorKind::Connect,
        Error::ConnectionReadTimeout
        | Error::ConnectionWriteTimeout
        | Error::HttpResponseTimeout => HttpErrorKind::Timeout,
        Error::ConnectionTerminated | Error::HttpResponseIncomplete => HttpErrorKind::Interrupted,
        _ => HttpErrorKind::Request,
    };
    HttpError::new(kind, error)
}
