//! The native component `database`, run in the kernel: `locket:database`, linked into an instance
//! that imports it, where each call is made through the instance's [`database::Client`], so its
//! appends are authored by the component and its reads admitted by the component's grants; and
//! [`Bridge`], what the database needs from the kernel.

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, UNIX_EPOCH};

use futures::StreamExt as _;
use futures::future::BoxFuture;
use http_body_util::BodyExt as _;
use object_store::client::{HttpError, HttpErrorKind, HttpRequest, HttpResponse, HttpResponseBody};
use schema::database::{Body, Hash, Item, Offset, Put, Record, Start};
use schema::declaration::Declaration;
use schema::interface::database::PEER;
use schema::{Error, Name, Principal, TopicName};
use tokio::sync::{oneshot, watch};
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, Destination, FutureReader, HasData, Linker, StreamProducer, StreamReader,
    StreamResult,
};

use crate::native::Handle;
use crate::state::State;
use crate::{Message, pipe};

#[expect(
    dead_code,
    reason = "bindgen generates every item of the WIT, and the kernel uses some"
)]
mod generated {
    wasmtime::component::bindgen!({
        path: ["../locket/wit"],
        inline: "
            package local:database;

            world database {
                import locket:database/database@1.0.0;
            }
        ",
        imports: { default: trappable },
        with: { "locket:kernel/types@3.0.0": crate::bindings::types },
    });
}

use generated::locket::database::database as wit;

/// The native component `database`.
pub(crate) struct Native {
    pub(crate) database: database::Database,
    /// The kernel, once it starts the component.
    kernel: Arc<OnceLock<Handle>>,
}

impl Native {
    /// Returns the database of the kernel of `host`, or of the operator's kernel if `host` is
    /// `None`, which keeps its store under `directory` and its bodies in `bodies` where the
    /// locket has no bucket, applies `declarations`, and derives its randomness from `seed`.
    pub(crate) fn new(
        host: Option<Name>,
        directory: PathBuf,
        bodies: Arc<dyn object_store::ObjectStore>,
        declarations: watch::Receiver<Option<Arc<Declaration>>>,
        seed: u64,
    ) -> Native {
        let kernel = Arc::new(OnceLock::new());
        let bridge = Bridge {
            kernel: Arc::clone(&kernel),
        };
        let database = database::Database::new(host, directory, bodies, bridge, declarations, seed);
        Native { database, kernel }
    }
}

impl crate::Native for Native {
    fn start(&self, kernel: Handle) {
        drop(self.kernel.set(kernel));
    }

    fn add_to_linker(&self, linker: &mut Linker<State>) -> wasmtime::Result<()> {
        wit::add_to_linker::<State, Linked>(linker, |state: &mut State| {
            (state.extension::<database::Client>())
                .expect("an instance linked to `database` is connected to it")
        })
    }

    fn connect(&self, principal: Principal, extensions: &mut http::Extensions) {
        extensions.insert(self.database.client(principal));
    }

    fn handle(
        &self,
        from: Principal,
        interface: &str,
        function: &str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        let (database, interface, function) = (
            self.database.clone(),
            interface.to_owned(),
            function.to_owned(),
        );
        Box::pin(async move {
            if interface != PEER {
                return Err(Error::Reject(format!(
                    "`database` does not handle `{interface}`"
                )));
            }
            database.handle(&from, &function, message).await
        })
    }

    fn state(&self) -> watch::Receiver<schema::kernel::State> {
        self.database.state()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        let database = self.database.clone();
        Box::pin(async move { database.close().await })
    }
}

/// `locket:database/database` as linked by bindgen, backed by the importer's client.
struct Linked;

impl HasData for Linked {
    type Data<'a> = &'a database::Client;
}

impl wit::Host for &database::Client {}

/// The return type of a function of `locket:database`.
type Answer<T> = wasmtime::Result<schema::Result<T>>;

/// A body's bytes and the future of their end, as the WIT carries them.
type Contents = crate::bindings::types::Contents;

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
                return Ok(Err(Error::from(error)));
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
            .map_err(Error::from))
    }

    async fn subscribe(
        accessor: &Accessor<T, Self>,
        topic: String,
        key: Option<String>,
        start: wit::Start,
    ) -> Answer<(StreamReader<wit::Item>, FutureReader<Result<(), Error>>)> {
        let client = accessor.with(|mut access| access.get().clone());
        let topic = match topic.parse::<TopicName>() {
            Ok(topic) => topic,
            Err(error) => return Ok(Err(Error::from(error))),
        };
        let start = match start {
            wit::Start::All => Start::All,
            wit::Start::Newest => Start::Newest,
        };
        let subscribed =
            schema::database::Database::subscribe(&client, &topic, key.as_deref(), start);
        let items = match subscribed.await {
            Ok(items) => items,
            Err(error) => return Ok(Err(Error::from(error))),
        };
        let (end, ended) = oneshot::channel();
        accessor.with(|mut store| {
            let producer = Items {
                items,
                end: Some(end),
            };
            let items = StreamReader::new(&mut store, producer)?;
            let ended = async move {
                let unread = || Error::Retry("the subscription was dropped before its end".into());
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
            Err(error) => return Ok(Err(Error::from(error))),
        };
        let contents = match schema::database::Database::read(&client, &hash).await {
            Ok(contents) => contents,
            Err(error) => return Ok(Err(Error::from(error))),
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
    end: Option<oneshot::Sender<Result<(), Error>>>,
}

impl Items {
    /// Sends `ended` and ends the stream.
    fn end(&mut self, ended: Result<(), Error>) -> Poll<wasmtime::Result<StreamResult>> {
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
            Poll::Ready(Some(Err(error))) => self.end(Err(Error::from(error))),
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

/// What the database needs from the kernel, through the handle the kernel starts it with:
/// requests to `database` on other hosts, the clock, the tokens of `database`, and requests to
/// the internet through `edge`.
struct Bridge {
    kernel: Arc<OnceLock<Handle>>,
}

impl Bridge {
    /// Returns the kernel's handle.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] before the kernel starts the database.
    fn kernel(&self) -> schema::Result<Handle> {
        let unstarted = || Error::Retry("`database` has not started".into());
        self.kernel.get().cloned().ok_or_else(unstarted)
    }
}

impl database::Kernel for Bridge {
    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        let (kernel, host) = (self.kernel(), host.clone());
        Box::pin(async move { kernel?.send(&host, PEER, function, message).await })
    }

    fn now(&self) -> Duration {
        let now = self.kernel.get().map(Handle::now);
        now.and_then(|now| now.duration_since(UNIX_EPOCH).ok())
            .unwrap_or_default()
    }

    fn token(&self, audience: &str) -> schema::Result<String> {
        self.kernel()?.token(audience)
    }

    fn http(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpResponse, HttpError>> {
        let kernel = self.kernel.get().cloned();
        Box::pin(async move {
            let kernel =
                kernel.ok_or_else(|| failed(wasmtime_wasi_http::Error::DestinationUnavailable))?;
            let request = request.map(|body| {
                let body = body.map_err(|error| {
                    wasmtime_wasi_http::Error::InternalError(Some(error.to_string()))
                });
                body.boxed_unsync()
            });
            let response = kernel.fetch(request).await.map_err(failed)?;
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
