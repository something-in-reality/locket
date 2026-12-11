//! `locket:log` as bindgen links it for one importer: `append` and `subscribe`, over the log as
//! the importer reaches it. The `log` host admits each by the importer's grant.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures::StreamExt as _;
use schema::log::Item;
use schema::{Principal, TopicName};
use tokio::sync::oneshot;
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, Destination, FutureReader, Linker, StreamProducer, StreamReader, StreamResult,
};

use super::{Served, View};
use crate::{Conflict, Error, Offset, Put, Record, Start, Subscription, When};

#[allow(
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    dead_code,
    clippy::all,
    reason = "bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    wasmtime::component::bindgen!({
        path: [
            "../locket/wit/component.wit",
            "../locket/wit/deps/clocks.wit",
            "../locket/wit/log.wit",
        ],
        world: "locket:log/imports",
        imports: { default: trappable },
        with: { "wasi:clocks": wasmtime_wasi::p3::bindings::clocks },
    });
}

use bindings::locket::component::types::Error as Refusal;
use bindings::locket::log::log as wit;
use wasmtime_wasi::p3::bindings::clocks::system_clock::Instant;

/// How a subscription ends, as its future resolves: `ok` once the importer drops its stream.
type End = Result<(), Refusal>;

/// Defines `locket:log/log` in `linker`, over the [`View`] `get` returns of an importer's store.
pub(super) fn add_to_linker<T: Send + 'static>(
    linker: &mut Linker<T>,
    get: fn(&mut T) -> View<'_>,
) -> wasmtime::Result<()> {
    wit::add_to_linker::<T, Served>(linker, get)
}

impl wit::Host for View<'_> {}

impl<T: Send + 'static> wit::HostWithStore<T> for Served {
    async fn append(
        accessor: &Accessor<T, Self>,
        puts: Vec<wit::Put>,
    ) -> wasmtime::Result<Result<Result<wit::Offset, wit::Conflict>, Refusal>> {
        let log = accessor.with(|mut access| access.get().access.log.clone());
        let puts: Result<Vec<Put>, Refusal> = puts.into_iter().map(Put::try_from).collect();
        let puts = match puts {
            Ok(puts) => puts,
            Err(refusal) => return Ok(Err(refusal)),
        };
        Ok(match log.append(puts).await {
            Ok(appended) => Ok(Ok(appended.start.into())),
            Err(Error::Conflict { index, newest }) => Ok(Err(Conflict {
                index: u32::try_from(index).unwrap_or(u32::MAX),
                newest,
            }
            .into())),
            Err(error) => Err(refused(&error)),
        })
    }

    async fn subscribe(
        accessor: &Accessor<T, Self>,
        topic: String,
        key: Option<String>,
        start: wit::Start,
    ) -> wasmtime::Result<Result<(StreamReader<wit::Item>, FutureReader<End>), Refusal>> {
        let log = accessor.with(|mut access| access.get().access.log.clone());
        let topic = match topic.parse::<TopicName>() {
            Ok(topic) => topic,
            Err(error) => return Ok(Err(Refusal::Reject(error.to_string()))),
        };
        let mut subscription = log.subscription(&topic, key.as_deref(), start.into());
        let first = match subscription.next().await {
            Some(Ok(first)) => first,
            Some(Err(error)) => return Ok(Err(refused(&error))),
            None => return Ok(Err(Refusal::Reject(String::from("the subscription ended")))),
        };
        let (ended, end) = oneshot::channel();
        let items = Items {
            subscription,
            ready: Some(first.into()),
            ended: Some(ended),
        };
        let subscribed = accessor.with(|mut store| -> wasmtime::Result<_> {
            let items = StreamReader::new(&mut store, items)?;
            let end = FutureReader::new(&mut store, async move {
                Ok::<End, wasmtime::Error>(end.await.unwrap_or(Ok(())))
            })?;
            Ok((items, end))
        })?;
        Ok(Ok(subscribed))
    }
}

/// A subscription as the `stream<item>` an importer reads: one item a read, and the error that
/// ends it sent to the stream's future.
struct Items {
    subscription: Subscription,
    /// The next item, read before the importer takes it: the first, which shows the
    /// subscription admitted, and one a read of no item waits for.
    ready: Option<wit::Item>,
    ended: Option<oneshot::Sender<End>>,
}

impl<D> StreamProducer<D> for Items {
    type Item = wit::Item;
    type Buffer = Option<wit::Item>;

    fn poll_produce<'a>(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        store: StoreContextMut<'a, D>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let this = self.get_mut();
        if this.ready.is_none() {
            match this.subscription.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(item))) => this.ready = Some(item.into()),
                Poll::Ready(ended) => {
                    let end = ended.map_or(Ok(()), |error| error.map(drop));
                    if let Some(ended) = this.ended.take() {
                        drop(ended.send(end.map_err(|error| refused(&error))));
                    }
                    return Poll::Ready(Ok(StreamResult::Dropped));
                }
                Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
                Poll::Pending => return Poll::Pending,
            }
        }
        if destination.remaining(store)? != Some(0) {
            destination.set_buffer(this.ready.take());
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

/// Returns `error` as `locket:component`'s `error`: `retry` where it is transient, with its
/// causes as text.
fn refused(error: &Error) -> Refusal {
    let reason = schema::Report::new(error).to_string();
    if error.is_transient() {
        Refusal::Retry(reason)
    } else {
        Refusal::Reject(reason)
    }
}

impl From<Item> for wit::Item {
    fn from(item: Item) -> wit::Item {
        match item {
            Item::Event(event) => wit::Item::Event(event.into()),
            Item::Bookmark(offset) => wit::Item::Bookmark(offset.into()),
        }
    }
}

impl From<Record> for wit::Event {
    fn from(event: Record) -> wit::Event {
        wit::Event {
            offset: event.offset.into(),
            key: event.key,
            value: event.value,
            author: event.author.into(),
            time: Instant {
                seconds: i64::try_from(event.time / 1000).unwrap_or(i64::MAX),
                nanoseconds: u32::try_from(event.time % 1000).unwrap_or_default() * 1_000_000,
            },
        }
    }
}

impl From<Principal> for wit::Principal {
    fn from(principal: Principal) -> wit::Principal {
        match principal {
            Principal::Component(placement) => wit::Principal::Component(wit::Placement {
                component: placement.component.to_string(),
                host: placement.host.to_string(),
            }),
            Principal::Operator => wit::Principal::Operator,
            Principal::Anonymous => wit::Principal::Anonymous,
        }
    }
}

impl From<Conflict> for wit::Conflict {
    fn from(conflict: Conflict) -> wit::Conflict {
        wit::Conflict {
            index: conflict.index,
            newest: conflict.newest.map(Offset::into),
        }
    }
}

impl From<wit::Start> for Start {
    fn from(start: wit::Start) -> Start {
        match start {
            wit::Start::All => Start::All,
            wit::Start::Newest => Start::Newest,
        }
    }
}

impl From<wit::When> for When {
    fn from(when: wit::When) -> When {
        match when {
            wit::When::Absent => When::Absent,
            wit::When::At(offset) => When::At(offset.into()),
        }
    }
}

impl TryFrom<wit::Put> for Put {
    type Error = Refusal;

    fn try_from(put: wit::Put) -> Result<Put, Refusal> {
        let topic = put.topic.parse::<TopicName>();
        Ok(Put {
            topic: topic.map_err(|error| Refusal::Reject(error.to_string()))?,
            key: put.key,
            value: put.value,
            when: put.when.map(When::from),
        })
    }
}
