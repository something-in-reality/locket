//! The database as a native component ([`kernel::Native`]): `locket:database/read` and
//! `locket:database/write`, linked into an instance that imports them, where each call goes through
//! a [`Client`] for the component, limited to the topics it is connected for, so its appends are
//! authored by the component; and the requests sent to `database`: those of
//! `locket:database/peer` from another instance, and those of the other two, the operations of
//! their sender.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures::StreamExt as _;
use futures::future::BoxFuture;
use kernel::{Message, State};
use schema::database::{Body, Expected, Hash, Item, Offset, Put, Record, Start};
use schema::native::DATABASE;
use schema::{Caller, Error, Interface, Site, TopicName, interface};
use tokio::sync::{oneshot, watch};
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, Destination, FutureReader, Linker, StreamProducer, StreamReader, StreamResult,
};

use crate::{Client, Database, Shared, serve};

#[expect(
    dead_code,
    reason = "bindgen generates every item of the WIT, and the database uses its types"
)]
mod generated {
    wasmtime::component::bindgen!({
        path: ["../locket/wit"],
        inline: "
            package local:database;

            world database {
                import locket:database/read@3.0.0;
                import locket:database/write@3.0.0;
            }
        ",
        imports: { default: trappable },
        with: { "locket:kernel/types": kernel::types },
    });
}

use generated::locket::database::{read, types, write};

impl kernel::Native for Database {
    fn add_to_linker(&self, linker: &mut Linker<State>) -> wasmtime::Result<()> {
        let mut linked = linker.instance(&interface::database::WRITE)?;
        let shared = Arc::clone(&self.shared);
        linked.func_wrap_concurrent(
            "append",
            move |accessor, (topic, puts): (String, Vec<write::Put>)| {
                let client = client(&shared, accessor);
                Box::pin(async move { Ok((append(accessor, client, topic, puts).await?,)) })
            },
        )?;
        let mut linked = linker.instance(&interface::database::READ)?;
        let shared = Arc::clone(&self.shared);
        linked.func_wrap_concurrent(
            "subscribe",
            move |accessor, (topic, key, start): (String, Option<String>, read::Start)| {
                let client = client(&shared, accessor);
                Box::pin(
                    async move { Ok((subscribe(accessor, client, topic, key, start).await?,)) },
                )
            },
        )?;
        let shared = Arc::clone(&self.shared);
        linked.func_wrap_concurrent("read", move |accessor, (topic, hash): (String, Vec<u8>)| {
            let client = client(&shared, accessor);
            Box::pin(async move { Ok((contents(accessor, client, topic, hash).await?,)) })
        })
    }

    fn handle(
        &self,
        from: Caller,
        interface: &Interface,
        function: &str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        let (database, interface, function) =
            (self.clone(), interface.clone(), function.to_owned());
        Box::pin(async move {
            if interface::database::PEER.serves(&interface) {
                serve::handle(&database.shared, &from, &function, message).await
            } else if interface::database::READ.serves(&interface)
                || interface::database::WRITE.serves(&interface)
            {
                serve::operation(&database.client(from), &function, message).await
            } else {
                Err(Error::Reject(format!(
                    "`database` does not handle `{interface}`"
                )))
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

/// Returns the database of `shared` as the instance that `accessor` calls from accesses it.
fn client(shared: &Arc<Shared>, accessor: &Accessor<State>) -> Client {
    let author = accessor.with(|mut access| access.get().caller().clone());
    Client::new(Arc::clone(shared), author)
}

/// Returns the topic `topic`, if the instance that `accessor` calls from is connected to the
/// database for calls of `interface` with it.
///
/// # Errors
///
/// Returns [`Error::Reject`] if it is not, or `topic` is not a topic's name.
fn admitted(
    accessor: &Accessor<State>,
    interface: &Interface,
    topic: &str,
) -> schema::Result<TopicName> {
    accessor.with(|mut access| access.get().admits(interface, &DATABASE, Some(topic)))?;
    Ok(topic.parse()?)
}

/// The return type of a function of `locket:database`.
type Answer<T> = wasmtime::Result<schema::Result<T>>;

/// A body's bytes and the future of their end, as the WIT carries them.
type Contents = kernel::types::Contents;

/// `append`, as `client` appends `batch` to `topic`, whose bodies are of the instance `accessor`
/// calls from.
async fn append(
    accessor: &Accessor<State>,
    client: Client,
    topic: String,
    batch: Vec<write::Put>,
) -> Answer<Result<u64, write::Conflict>> {
    let topic = match admitted(accessor, &interface::database::WRITE, &topic) {
        Ok(topic) => topic,
        Err(error) => {
            for (mut stream, mut end) in batch.into_iter().filter_map(|put| put.body) {
                stream.close_with(accessor)?;
                end.close_with(accessor)?;
            }
            return Ok(Err(error));
        }
    };
    let mut puts = Vec::with_capacity(batch.len());
    for put in batch {
        let body = match put.body {
            Some(contents) => {
                Some(accessor.with(|mut store| kernel::types::bytes(&mut store, contents))?)
            }
            None => None,
        };
        puts.push(Put {
            key: put.key,
            value: put.value,
            body,
            expected: put.expected.map(|expected| match expected {
                write::Expected::Absent => Expected::Absent,
                write::Expected::Newest(offset) => Expected::Newest(Offset::from(offset)),
            }),
        });
    }
    let appended = schema::database::Database::append(&client, &topic, puts).await;
    Ok(appended
        .map(|appended| {
            appended.map(u64::from).map_err(|conflict| write::Conflict {
                index: conflict.index,
                newest: conflict.newest.map(u64::from),
            })
        })
        .map_err(Error::from))
}

/// `subscribe`, as `client` subscribes to `topic`, or its key `key`, from `start`, with the items
/// a stream of the instance `accessor` calls from.
async fn subscribe(
    accessor: &Accessor<State>,
    client: Client,
    topic: String,
    key: Option<String>,
    start: read::Start,
) -> Answer<(StreamReader<read::Item>, FutureReader<Result<(), Error>>)> {
    let topic = match admitted(accessor, &interface::database::READ, &topic) {
        Ok(topic) => topic,
        Err(error) => return Ok(Err(error)),
    };
    let start = match start {
        read::Start::All => Start::All,
        read::Start::Newest => Start::Newest,
        read::Start::After(offset) => Start::After(Offset::from(offset)),
    };
    let subscribed = schema::database::Database::subscribe(&client, &topic, key.as_deref(), start);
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

/// `read`, as `client` reads the body `hash` of `topic`, as contents of the instance `accessor`
/// calls from.
async fn contents(
    accessor: &Accessor<State>,
    client: Client,
    topic: String,
    hash: Vec<u8>,
) -> Answer<Contents> {
    let named = admitted(accessor, &interface::database::READ, &topic)
        .and_then(|topic| Ok((topic, Hash::try_from(&hash[..])?)));
    let (topic, hash) = match named {
        Ok(named) => named,
        Err(error) => return Ok(Err(error)),
    };
    let contents = match schema::database::Database::read(&client, &topic, &hash).await {
        Ok(contents) => contents,
        Err(error) => return Ok(Err(Error::from(error))),
    };
    accessor.with(|mut store| Ok(Ok(kernel::types::contents(&mut store, contents)?)))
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
    type Item = read::Item;
    type Buffer = Option<read::Item>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _: StoreContextMut<'a, D>,
        mut destination: Destination<'a, read::Item, Self::Buffer>,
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
fn item_of(item: Item) -> read::Item {
    let record = match item {
        Item::Bookmark(offset) => return read::Item::Bookmark(offset.into()),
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
        Caller::Component(placement) => types::Caller::Component(types::Placement {
            component: placement.component.to_string(),
            site: match placement.site {
                Site::Host(host) => types::Site::Host(host.to_string()),
                Site::Operator => types::Site::Operator,
            },
        }),
        Caller::Operator => types::Caller::Operator,
        Caller::User { user, host } => types::Caller::User(types::User {
            user: user.to_string(),
            host: host.to_string(),
        }),
    };
    let time = types::Instant {
        seconds: i64::try_from(time / 1000).unwrap_or(i64::MAX),
        nanoseconds: u32::try_from(time % 1000).expect("below a thousand") * 1_000_000,
    };
    read::Item::Event(types::Event {
        offset: offset.into(),
        key,
        value,
        body: body.map(|Body { hash, size }| types::Body {
            hash: hash.0.to_vec(),
            size,
        }),
        author,
        time,
    })
}
