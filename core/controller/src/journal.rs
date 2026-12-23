//! What a controller's events say, and those it has yet to send.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::pending;
use std::time::Duration;

use futures::future::{Either, select};
use locket::schema::database::{self, Database as _, Position, Put};
use locket::schema::thing::{At, Key, Stage, Thing, Whose};
use locket::schema::{Error, Event as _, Result};
use locket::{Database, Topic, sleep};

/// What a controller needs of the world besides the declarations: its events, and time.
pub(crate) trait World {
    /// Returns the newest event of `controller` and of each of its things, waiting for the
    /// database.
    async fn read(&self, controller: &Key) -> Result<Vec<(Position, Thing)>>;

    /// Publishes `thing` as the newest event of `key`, or its removal, caused by the event at
    /// `cause`, and returns its place.
    async fn append(
        &self,
        key: &Key,
        thing: Option<&Thing>,
        cause: Option<Position>,
    ) -> Result<Position>;

    /// Waits until the newest event of `key`, which nobody else writes, is not the one at `sent`: the
    /// database is another one. Never returns where it does not answer.
    async fn replaced(&self, key: &Key, sent: Option<Position>);

    /// Waits `time`.
    async fn sleep(&self, time: Duration);
}

/// The locket's database and the host's clock.
#[derive(Debug)]
pub(crate) struct Locket;

impl World for Locket {
    async fn read(&self, controller: &Key) -> Result<Vec<(Position, Thing)>> {
        let followed = Topic::<Thing>::new().follow().await?;
        let events = followed.table().iter();
        let events = events.filter_map(|(_, event)| Some((event.position, event.value.clone()?)));
        let own = |(_, thing): &(Position, Thing)| {
            (&thing.key.host, &thing.key.controller) == (&controller.host, &controller.controller)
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

    async fn replaced(&self, key: &Key, sent: Option<Position>) {
        let replaced = async {
            let mut followed = Topic::<Thing>::new().follow_key(key).await?;
            let newest = followed.table().get(&key.to_string());
            if newest.map(|event| event.position) == sent {
                followed.changed().await?;
            }
            Ok::<_, Error>(())
        };
        if replaced.await.is_err() {
            pending().await
        }
    }

    async fn sleep(&self, time: Duration) {
        sleep(time).await;
    }
}

/// How long a controller that does not wait for the database gives it to answer.
const PATIENCE: Duration = Duration::from_secs(10);

/// What caused an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cause {
    /// The controller's own newest event of this key when the event is sent.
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

/// The newest event of a controller and of each of its things, kept as it publishes more.
///
/// An event is kept as soon as it is recorded, and sent in the order recorded. One whose answer was
/// lost is sent again, which leaves the newest event of its key as it is. So is one that the database
/// is found to lack, as where its host lost its disk or it was restored from an older copy.
#[derive(Debug)]
pub(crate) struct Journal<'w, W> {
    world: &'w W,
    /// The controller's own key.
    controller: Key,
    newest: BTreeMap<Key, Thing>,
    /// Where the database has the newest event of each key.
    sent: BTreeMap<Key, Position>,
    unsent: VecDeque<Unsent>,
    /// Whether what the database holds was read since [`Journal::refresh`].
    read: bool,
    /// Whether the database did not answer when it was last asked.
    away: bool,
}

impl<'w, W: World> Journal<'w, W> {
    pub(crate) fn new(world: &'w W, controller: Key) -> Journal<'w, W> {
        Journal {
            world,
            controller,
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

    /// Returns the key of the controller itself.
    pub(crate) fn controller(&self) -> &Key {
        &self.controller
    }

    /// Returns the key of the thing `name` at `place`.
    pub(crate) fn key(&self, place: &str, name: &str) -> Key {
        Key {
            thing: Some(At {
                place: place.to_owned(),
                name: name.to_owned(),
            }),
            ..self.controller.clone()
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

    /// Returns whether the database did not answer when it was last asked.
    pub(crate) fn is_away(&self) -> bool {
        self.away
    }

    /// Returns whether every recorded event is sent.
    pub(crate) fn is_sent(&self) -> bool {
        self.unsent.is_empty()
    }

    /// Has the next [`Journal::sync`] ask the database again, whether or not it answered before, and
    /// read what it holds.
    pub(crate) fn refresh(&mut self) {
        self.away = false;
        self.read = false;
    }

    /// Waits until the database is another one than the controller's own newest event was sent to.
    pub(crate) async fn replaced(&self) {
        let sent = self.sent.get(&self.controller).copied();
        self.world.replaced(&self.controller, sent).await;
    }

    /// Reads what the database holds, once after each [`Journal::refresh`], and sends each event that it
    /// lacks. Where `waits` is false, an answer is waited for only [`PATIENCE`], and none is needed.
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
            let held = self.world.read(&self.controller).await?;
            self.compare(held);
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

    /// Takes `held`, all that the database holds. A key with an event that is not sent stays as it is. Of
    /// the others, what only the database has is kept, and what it lacks, or has otherwise, is to be sent
    /// again: before what is not sent, but for the controller's own event, which is last, so that
    /// nobody reads that it is settled before the things that it speaks of. A thing that nothing marks,
    /// found before `held` was read, is the locket's where `held` says so.
    fn compare(&mut self, held: Vec<(Position, Thing)>) {
        let ours = held.iter().filter(|(_, thing)| thing.whose == Whose::Ours);
        let ours: BTreeSet<&Key> = ours.map(|(_, thing)| &thing.key).collect();
        let unsent = self.unsent.iter_mut();
        let unsent = unsent.filter_map(|event| event.thing.as_mut());
        for thing in unsent.chain(self.newest.values_mut()) {
            if thing.whose == Whose::Unmarked && ours.contains(&thing.key) {
                thing.whose = Whose::Ours;
            }
        }
        let unsent = self.unsent.iter().map(|event| event.key.clone());
        let unsent: BTreeSet<Key> = unsent.collect();
        let positions = held.iter();
        self.sent = positions
            .map(|(position, thing)| (thing.key.clone(), *position))
            .collect();
        let held = held
            .into_iter()
            .map(|(_, thing)| (thing.key.clone(), thing));
        let mut held: BTreeMap<Key, Thing> = held.collect();
        held.retain(|key, _| !unsent.contains(key));
        for (key, thing) in self.newest.iter().rev() {
            if unsent.contains(key) || held.get(key) == Some(thing) {
                continue;
            }
            let again = Unsent {
                key: key.clone(),
                thing: Some(thing.clone()),
                cause: None,
            };
            if *key == self.controller {
                self.unsent.push_back(again);
            } else {
                self.unsent.push_front(again);
            }
        }
        for (key, thing) in held {
            self.newest.entry(key).or_insert(thing);
        }
    }
}
