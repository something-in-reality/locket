//! [`Log`], the log's two operations through `locket:log`, and on top of it [`Topic`],
//! [`Subscription`] and [`Followed`]: a topic of the log typed by its event, as `schema` defines
//! them for any [`schema::log::Log`].

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures::Stream;
use schema::log::{Conflict, Item, Offset, Put, Record, Start, When};
use schema::{Error, Placement, Principal, Result, TopicName};
use wit_bindgen::{FutureReader, StreamReader};

use crate::component::types::Error as Refusal;
use crate::log::log as wit;

/// The topic of `E`, accessed by the component through `locket:log`.
pub type Topic<E> = schema::log::Topic<E, Log>;

/// A subscription to the topic of `E` through `locket:log`.
pub type Subscription<E> = schema::log::Subscription<E, Log>;

/// A subscription to the topic of `E` through `locket:log`, and the table it folds.
pub type Followed<E> = schema::log::Followed<E, Log>;

/// The log as accessed by the component: the `append` and `subscribe` of `locket:log`.
///
/// The component's grant names each topic and whether the component may write it; the `log`
/// host rejects any operation that the grant does not allow. A subscription returns once a `log`
/// host admits it; if that host is lost, the kernel resumes the subscription without repeating
/// any item.
#[derive(Debug, Clone, Copy, Default)]
pub struct Log;

impl schema::log::Log for Log {
    type Error = Error;
    type Items = Items;

    /// Appends `puts` through `locket:log`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the component has no grant to write a put's topic, may not
    /// write a put's key, or a put exceeds the log's limits. Returns [`Error::Retry`] if no
    /// leading `log` host responded, in which case the puts may still have been appended, or if
    /// the leader rejected them based on an older declaration than the one stored on the
    /// component's host.
    async fn append(&self, puts: Vec<Put>) -> Result<std::result::Result<Offset, Conflict>> {
        let puts = puts.into_iter().map(|put| wit::Put {
            topic: put.topic.to_string(),
            key: put.key,
            value: put.value,
            when: put.when.map(|when| match when {
                When::Absent => wit::When::Absent,
                When::At(offset) => wit::When::At(offset.into()),
            }),
        });
        let appended = wit::append(puts.collect()).await?;
        Ok(appended.map(Offset::from).map_err(|conflict| Conflict {
            index: conflict.index,
            newest: conflict.newest.map(Offset::from),
        }))
    }

    /// Subscribes through `locket:log`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the component has no grant to read the topic in a
    /// declaration at least as new as the one stored on its host.
    async fn subscribe(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Items> {
        let start = match start {
            Start::All => wit::Start::All,
            Start::Newest => wit::Start::Newest,
        };
        let key = key.map(str::to_owned);
        let (items, end) = wit::subscribe(topic.to_string(), key, start).await?;
        Ok(Items {
            topic: topic.clone(),
            read: Some(read(items)),
            end: Some(Box::pin(end.into_future())),
        })
    }

    /// Writes a report of the event to standard error.
    fn undecodable(topic: &TopicName, end: Offset, error: &postcard::Error) {
        eprintln!("an event of `{topic}` before {end} is not its type: {error}");
    }
}

/// The items of a subscription through `locket:log`: each [`Item`], then the error that ended
/// the subscription, if there was one.
///
/// The read of an item is kept across calls, so a read dropped before it returns loses no item.
pub struct Items {
    topic: TopicName,
    /// The read of the next item, or `None` once the items have ended.
    read: Option<Read>,
    /// How the subscription ended, read once its items have ended.
    end: Option<Pin<Box<<FutureReader<End> as IntoFuture>::IntoFuture>>>,
}

/// How a subscription ended, as returned by its future.
type End = std::result::Result<(), Refusal>;

/// The read of a stream's next item, which returns the stream and the item, or `None` at the end
/// of the stream.
type Read = Pin<Box<dyn Future<Output = (StreamReader<wit::Item>, Option<wit::Item>)> + Send>>;

/// Returns the read of the next item of `items`.
fn read(mut items: StreamReader<wit::Item>) -> Read {
    Box::pin(async move {
        let item = items.next().await;
        (items, item)
    })
}

impl std::fmt::Debug for Items {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Items")
            .field("topic", &self.topic)
            .finish_non_exhaustive()
    }
}

impl Stream for Items {
    type Item = Result<Item>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Item>>> {
        let this = self.get_mut();
        if let Some(reading) = &mut this.read {
            let (items, item) = ready!(reading.as_mut().poll(cx));
            this.read = None;
            if let Some(item) = item {
                this.read = Some(read(items));
                return Poll::Ready(Some(item_of(&this.topic, item)));
            }
        }
        if let Some(end) = &mut this.end {
            let ended = ready!(end.as_mut().poll(cx));
            this.end = None;
            if let Err(refusal) = ended {
                return Poll::Ready(Some(Err(refusal.into())));
            }
        }
        Poll::Ready(None)
    }
}

/// Converts `item` of `topic` to the log's own type.
///
/// # Errors
///
/// Returns [`Error::Reject`] for an event whose author is not a valid component and host name,
/// or whose time is before the Unix epoch or out of range.
fn item_of(topic: &TopicName, item: wit::Item) -> Result<Item> {
    let event = match item {
        wit::Item::Bookmark(offset) => return Ok(Item::Bookmark(offset.into())),
        wit::Item::Event(event) => event,
    };
    let author = match event.author {
        wit::Principal::Component(placement) => Principal::Component(Placement {
            component: placement.component.parse()?,
            host: placement.host.parse()?,
        }),
        wit::Principal::Operator => Principal::Operator,
    };
    let refused = || Error::Reject(format!("invalid event time: {:?}", event.time));
    let seconds = u64::try_from(event.time.seconds).map_err(|_| refused())?;
    let milliseconds = u64::from(event.time.nanoseconds / 1_000_000);
    let time = (seconds.checked_mul(1000))
        .and_then(|time| time.checked_add(milliseconds))
        .ok_or_else(refused)?;
    Ok(Item::Event(Record {
        topic: topic.clone(),
        offset: event.offset.into(),
        key: event.key,
        value: event.value,
        author,
        time,
    }))
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::Event as _;
    use schema::kernel::Status;
    use wasip3::clocks::system_clock::Instant;

    use super::*;

    /// Returns an event by `author` at `seconds`, as yielded by `locket:log`.
    fn event(author: wit::Principal, seconds: i64) -> wit::Item {
        wit::Item::Event(wit::Event {
            offset: 3,
            key: String::new(),
            value: None,
            author,
            time: Instant {
                seconds,
                nanoseconds: 250_000_000,
            },
        })
    }

    #[test]
    fn an_event_is_read_with_its_author_and_its_time_in_milliseconds() {
        let read = item_of(&Status::TOPIC, event(wit::Principal::Operator, 2));
        let read = read.expect("an event");
        let Item::Event(record) = read else {
            panic!("an event: {read:?}");
        };
        assert_eq!((record.author, record.time), (Principal::Operator, 2250));
    }

    #[test]
    fn an_event_whose_author_or_time_does_not_parse_is_refused() {
        let unnamed = wit::Principal::Component(wit::Placement {
            component: "Not a name".to_owned(),
            host: "cloud".to_owned(),
        });
        let refused = [
            item_of(&Status::TOPIC, event(unnamed, 2)),
            item_of(&Status::TOPIC, event(wit::Principal::Operator, -1)),
            item_of(&Status::TOPIC, event(wit::Principal::Operator, i64::MAX)),
        ];
        for read in refused {
            assert_matches!(read, Err(Error::Reject(_)));
        }
    }
}
