//! What a maker's events say, and those it has yet to send.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use futures::future::{Either, select};
use locket::schema::database::{self, Database as _, Position, Put};
use locket::schema::thing::{At, Key, Stage, Thing};
use locket::schema::{Error, Event as _, Result};
use locket::{Database, Topic, sleep};

/// What a maker needs of the world besides the declarations: its events, and time.
pub(crate) trait World {
    /// Returns the newest event of `maker` and of each of its things, waiting for the database.
    async fn read(&self, maker: &Key) -> Result<Vec<(Position, Thing)>>;

    /// Publishes `thing` as the newest event of `key`, or its removal, caused by the event at
    /// `cause`, and returns its place.
    async fn append(
        &self,
        key: &Key,
        thing: Option<&Thing>,
        cause: Option<Position>,
    ) -> Result<Position>;

    /// Waits `time`.
    async fn sleep(&self, time: Duration);
}

/// The locket's database and the host's clock.
#[derive(Debug)]
pub(crate) struct Locket;

impl World for Locket {
    async fn read(&self, maker: &Key) -> Result<Vec<(Position, Thing)>> {
        let followed = Topic::<Thing>::new().follow().await?;
        let events = followed.table().iter();
        let events = events.filter_map(|(_, event)| Some((event.position, event.value.clone()?)));
        let own = |(_, thing): &(Position, Thing)| {
            (&thing.key.host, &thing.key.maker) == (&maker.host, &maker.maker)
        };
        Ok(events.filter(own).collect())
    }

    async fn append(
        &self,
        key: &Key,
        thing: Option<&Thing>,
        cause: Option<Position>,
    ) -> Result<Position> {
        let put = thing.map_or_else(|| Put::delete::<Thing>(key), Put::set);
        let appended = Database.append(&Thing::TOPIC, vec![put], cause).await?;
        appended.map_err(|conflict| database::Error::Conflict(conflict).into())
    }

    async fn sleep(&self, time: Duration) {
        sleep(time).await;
    }
}

/// How long a maker that does not wait for the database gives it to answer.
const PATIENCE: Duration = Duration::from_secs(10);

/// What caused an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cause {
    /// The maker's own newest event of this key when the event is sent.
    Own(Key),
    /// The event at this place.
    Event(Position),
}

/// An event that is not sent yet.
#[derive(Debug)]
struct Unsent {
    key: Key,
    thing: Option<Thing>,
    cause: Option<Cause>,
}

/// The newest event of a maker and of each of its things, kept as it publishes more.
///
/// An event is kept as soon as it is recorded, and sent in the order recorded. One whose answer was
/// lost is sent again, which leaves the newest event of its key as it is.
#[derive(Debug)]
pub(crate) struct Journal<'w, W> {
    world: &'w W,
    /// The maker's own key.
    maker: Key,
    newest: BTreeMap<Key, Thing>,
    sent: BTreeMap<Key, Position>,
    unsent: VecDeque<Unsent>,
    /// Whether the events that the database held when the maker started have been read.
    read: bool,
    /// Whether the database did not answer when it was last asked.
    away: bool,
}

impl<'w, W: World> Journal<'w, W> {
    pub(crate) fn new(world: &'w W, maker: Key) -> Journal<'w, W> {
        Journal {
            world,
            maker,
            newest: BTreeMap::new(),
            sent: BTreeMap::new(),
            unsent: VecDeque::new(),
            read: false,
            away: false,
        }
    }

    pub(crate) fn world(&self) -> &'w W {
        self.world
    }

    /// Returns the key of the maker itself.
    pub(crate) fn maker(&self) -> &Key {
        &self.maker
    }

    /// Returns the key of the thing `name` at `place`.
    pub(crate) fn key(&self, place: &str, name: &str) -> Key {
        Key {
            thing: Some(At {
                place: place.to_owned(),
                name: name.to_owned(),
            }),
            ..self.maker.clone()
        }
    }

    /// Returns the newest event of `key`.
    pub(crate) fn newest(&self, key: &Key) -> Option<&Thing> {
        self.newest.get(key)
    }

    /// Returns each thing with an event, with its place and name.
    pub(crate) fn things(&self) -> impl Iterator<Item = (&At, &Thing)> {
        let things = self.newest.iter();
        things.filter_map(|(key, thing)| Some((key.thing.as_ref()?, thing)))
    }

    /// Returns each thing with an event at `place`, by name.
    pub(crate) fn at(&self, place: &str) -> impl Iterator<Item = (&str, &Thing)> {
        let things = self.things().filter(move |(at, _)| at.place == place);
        things.map(|(at, thing)| (at.name.as_str(), thing))
    }

    /// Records `thing` as the newest event of its key, unless the newest already says so. It is
    /// caused by the change that the newest event says is being made, and otherwise by `cause`.
    pub(crate) fn record(&mut self, thing: Thing, cause: Option<&Cause>) {
        let key = thing.key.clone();
        let newest = self.newest.get(&key);
        let settled = |newest: &&Thing| {
            let as_new = Thing {
                serial: thing.serial,
                ..(*newest).clone()
            };
            key.thing.is_some() && thing.stage == Stage::Settled && as_new == thing
        };
        if newest.is_some_and(|newest| *newest == thing) || newest.filter(settled).is_some() {
            return;
        }
        let cause = self.cause(&key, cause);
        self.newest.insert(key.clone(), thing.clone());
        self.unsent.push_back(Unsent {
            key,
            thing: Some(thing),
            cause,
        });
    }

    /// Records that `key` is gone, caused as in [`Journal::record`].
    pub(crate) fn remove(&mut self, key: &Key, cause: Option<&Cause>) {
        let cause = self.cause(key, cause);
        if self.newest.remove(key).is_some() {
            self.unsent.push_back(Unsent {
                key: key.clone(),
                thing: None,
                cause,
            });
        }
    }

    fn cause(&self, key: &Key, cause: Option<&Cause>) -> Option<Cause> {
        let stage = self.newest.get(key).map(|newest| &newest.stage);
        match stage {
            Some(Stage::Making(_) | Stage::Failing(..)) => Some(Cause::Own(key.clone())),
            _ => cause.cloned(),
        }
    }

    /// Returns whether every recorded event is sent.
    pub(crate) fn is_sent(&self) -> bool {
        self.unsent.is_empty()
    }

    /// Asks the database again, whether or not it answered before.
    pub(crate) fn retry(&mut self) {
        self.away = false;
    }

    /// Reads the events that the database held when the maker started, once, and sends each recorded
    /// one. Where `waits` is false, an answer is waited for only [`PATIENCE`], and none is needed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where `waits` is true and the database does not answer.
    pub(crate) async fn sync(&mut self, waits: bool) -> Result<()> {
        if waits {
            return self.exchange().await;
        }
        if self.away {
            return Ok(());
        }
        let world = self.world;
        let answered = {
            let exchange = std::pin::pin!(self.exchange());
            let patience = std::pin::pin!(world.sleep(PATIENCE));
            matches!(select(exchange, patience).await, Either::Left((Ok(()), _)))
        };
        self.away = !answered;
        Ok(())
    }

    /// Reads what is not read, and sends what is not sent.
    async fn exchange(&mut self) -> Result<()> {
        if !self.read {
            for (position, thing) in self.world.read(&self.maker).await? {
                self.sent.entry(thing.key.clone()).or_insert(position);
                self.newest.entry(thing.key.clone()).or_insert(thing);
            }
            self.read = true;
        }
        while let Some(event) = self.unsent.front() {
            let cause = event.cause.as_ref().and_then(|cause| match cause {
                Cause::Own(key) => self.sent.get(key).copied(),
                Cause::Event(position) => Some(*position),
            });
            let thing = event.thing.as_ref();
            match self.world.append(&event.key, thing, cause).await {
                Ok(position) => drop(self.sent.insert(event.key.clone(), position)),
                Err(error @ Error::Retry(_)) => return Err(error),
                Err(Error::Reject(reason)) => {
                    eprintln!("the event of `{}` was refused: {reason}", event.key);
                }
            }
            self.unsent.pop_front();
        }
        Ok(())
    }
}
