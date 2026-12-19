//! The database as a native component ([`kernel::Native`]): `locket:database/database`, linked
//! into an instance that imports it, where each call goes through the instance's [`Client`], so
//! its appends are authored by the component and its reads admitted by the component's grants;
//! and the requests sent to `database`: those of `locket:database/peer` from another instance,
//! and those of `locket:database/database`, the operations of their sender.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures::StreamExt as _;
use futures::future::BoxFuture;
use kernel::{Handle, Message, State};
use schema::database::{Body, Expected, Hash, Item, Offset, Put, Record, Start};
use schema::{Error, Principal, Site, TopicName, interface};
use tokio::sync::{oneshot, watch};
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, Destination, FutureReader, HasData, Linker, StreamProducer, StreamReader,
    StreamResult,
};

use crate::{Client, Database, serve};

#[expect(
    dead_code,
    reason = "bindgen generates every item of the WIT, and the database uses some"
)]
mod generated {
    wasmtime::component::bindgen!({
        path: ["../locket/wit"],
        inline: "
            package local:database;

            world database {
                import locket:database/database@2.0.0;
            }
        ",
        imports: { default: trappable },
        with: { "locket:kernel/types": kernel::types },
    });
}

use generated::locket::database::database as wit;

impl kernel::Native for Database {
    fn start(&self, kernel: Handle) {
        self.start(kernel);
    }

    fn add_to_linker(&self, linker: &mut Linker<State>) -> wasmtime::Result<()> {
        wit::add_to_linker::<State, Linked>(linker, |state: &mut State| {
            (state.extension::<Client>())
                .expect("an instance linked to `database` is connected to it")
        })
    }

    fn connect(&self, principal: Principal, extensions: &mut http::Extensions) {
        extensions.insert(self.client(principal));
    }

    fn handle(
        &self,
        from: Principal,
        interface: &str,
        function: &str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        let (database, interface, function) =
            (self.clone(), interface.to_owned(), function.to_owned());
        Box::pin(async move {
            let serves = |export| interface::serves(export, &interface);
            match interface.as_str() {
                _ if serves(interface::database::PEER) => {
                    serve::handle(&database.shared, &from, &function, message).await
                }
                _ if serves(interface::database::DATABASE) => {
                    serve::operation(&database.client(from), &function, message).await
                }
                interface => Err(Error::Reject(format!(
                    "`database` does not handle `{interface}`"
                ))),
            }
        })
    }

    fn state(&self) -> watch::Receiver<schema::kernel::State> {
        self.shared.state.subscribe()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        drop(self.shared.supervisor.lock().take());
        if let Some(member) = self.shared.member.send_replace(None) {
            member.shutdown();
        }
        Box::pin(std::future::ready(()))
    }
}

/// `locket:database/database` as linked by bindgen, backed by the importer's client.
struct Linked;

impl HasData for Linked {
    type Data<'a> = &'a Client;
}

impl wit::Host for &Client {}

/// The return type of a function of `locket:database`.
type Answer<T> = wasmtime::Result<schema::Result<T>>;

/// A body's bytes and the future of their end, as the WIT carries them.
type Contents = kernel::types::Contents;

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
                Some(contents) => {
                    Some(accessor.with(|mut store| kernel::types::bytes(&mut store, contents))?)
                }
                None => None,
            };
            puts.push(Put {
                topic,
                key: put.key,
                value: put.value,
                body,
                expected: put.expected.map(|expected| match expected {
                    wit::Expected::Absent => Expected::Absent,
                    wit::Expected::Newest(offset) => Expected::Newest(Offset::from(offset)),
                }),
            });
        }
        let appended = schema::database::Database::append(&client, puts).await;
        Ok(appended
            .map(|appended| {
                appended.map(u64::from).map_err(|conflict| wit::Conflict {
                    index: conflict.index,
                    newest: conflict.newest.map(u64::from),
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
            wit::Start::After(offset) => Start::After(Offset::from(offset)),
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
        accessor.with(|mut store| Ok(Ok(kernel::types::contents(&mut store, contents)?)))
    }
}

/// A subscription's items, as the stream of an instance produces them: each item, then the
/// subscription's end on `end`.
struct Items {
    items: crate::Items,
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
            site: match placement.site {
                Site::Host(host) => wit::Site::Host(host.to_string()),
                Site::Operator => wit::Site::Operator,
            },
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
