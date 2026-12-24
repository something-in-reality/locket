//! What a controller's events say, and those that it has yet to send.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::pending;
use std::time::Duration;

use futures::future::{Either, select};
use locket::schema::database::{self, Database as _, Position, Put};
use locket::schema::resource::{At, Key, Resource, Stage, Whose};
use locket::schema::{Error, Event as _, Result};
use locket::{Database, Topic, sleep};

/// What a controller needs of the world besides the declarations: its events, and time.
pub(crate) trait World {
    /// Returns the newest event of `controller` and of each of its resources.
    async fn read(&self, controller: &Key) -> Result<Vec<(Position, Resource)>>;

    async fn append(
        &self,
        key: &Key,
        resource: Option<&Resource>,
        cause: Option<Position>,
    ) -> Result<Position>;

    /// Waits until the newest event of `key`, which nobody else writes, is not the one at `sent`:
    /// the database is another one. Never returns where it does not answer.
    async fn replaced(&self, key: &Key, sent: Option<Position>);

    async fn sleep(&self, time: Duration);
}

#[derive(Debug)]
pub(crate) struct Locket;

impl World for Locket {
    async fn read(&self, controller: &Key) -> Result<Vec<(Position, Resource)>> {
        let followed = Topic::<Resource>::new().follow().await?;
        let events = followed.table().iter();
        let events = events.filter_map(|(_, event)| Some((event.position, event.value.clone()?)));
        let own = |(_, resource): &(Position, Resource)| {
            (&resource.key.host, &resource.key.controller)
                == (&controller.host, &controller.controller)
        };
        Ok(events.filter(own).collect())
    }

    async fn append(
        &self,
        key: &Key,
        resource: Option<&Resource>,
        cause: Option<Position>,
    ) -> Result<Position> {
        let put = resource.map_or_else(|| Put::delete::<Resource>(key), Put::set);
        let appended = Database.append(&Resource::TOPIC, vec![put], cause).await?;
        appended.map_err(|conflict| database::Error::Conflict(conflict).into())
    }

    async fn replaced(&self, key: &Key, sent: Option<Position>) {
        let replaced = async {
            let mut followed = Topic::<Resource>::new().follow_key(key).await?;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cause {
    /// The controller's newest event of this key when the event is sent.
    Own(Key),
    Event(Position),
}

#[derive(Debug)]
struct Unsent {
    key: Key,
    resource: Option<Resource>,
    cause: Option<Cause>,
}

/// The newest event of a controller and of each of its resources. Each is kept as soon as it is
/// recorded, and sent in that order. One whose answer was lost is sent again, and so is one that
/// the database is found to lack, as where it was restored from an older copy.
#[derive(Debug)]
pub(crate) struct Journal<'w, W> {
    world: &'w W,
    controller: Key,
    newest: BTreeMap<Key, Resource>,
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

    pub(crate) fn controller(&self) -> &Key {
        &self.controller
    }

    pub(crate) fn key(&self, place: &str, name: &str) -> Key {
        Key {
            resource: Some(At {
                place: place.to_owned(),
                name: name.to_owned(),
            }),
            ..self.controller.clone()
        }
    }

    pub(crate) fn newest(&self, key: &Key) -> Option<&Resource> {
        self.newest.get(key)
    }

    pub(crate) fn resources(&self) -> impl Iterator<Item = (&At, &Resource)> {
        let resources = self.newest.iter();
        resources.filter_map(|(key, resource)| Some((key.resource.as_ref()?, resource)))
    }

    pub(crate) fn at(&self, place: &str) -> impl Iterator<Item = (&str, &Resource)> {
        let resources = self.resources().filter(move |(at, _)| at.place == place);
        resources.map(|(at, resource)| (at.name.as_str(), resource))
    }

    /// Records `resource` as the newest event of its key, unless the newest already says so. Its cause
    /// is the change that the newest event says is being made, or else `cause`.
    pub(crate) fn record(&mut self, resource: Resource, cause: Option<&Cause>) {
        let key = resource.key.clone();
        let newest = self.newest.get(&key);
        let settled = |newest: &&Resource| {
            let as_new = Resource {
                serial: resource.serial,
                ..(*newest).clone()
            };
            key.resource.is_some() && resource.stage == Stage::Settled && as_new == resource
        };
        if newest.is_some_and(|newest| *newest == resource) || newest.filter(settled).is_some() {
            return;
        }
        let cause = self.cause(&key, cause);
        self.newest.insert(key.clone(), resource.clone());
        self.unsent.push_back(Unsent {
            key,
            resource: Some(resource),
            cause,
        });
    }

    pub(crate) fn remove(&mut self, key: &Key, cause: Option<&Cause>) {
        let cause = self.cause(key, cause);
        if self.newest.remove(key).is_some() {
            self.unsent.push_back(Unsent {
                key: key.clone(),
                resource: None,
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

    pub(crate) fn is_away(&self) -> bool {
        self.away
    }

    pub(crate) fn is_sent(&self) -> bool {
        self.unsent.is_empty()
    }

    /// Has the next [`Journal::sync`] ask the database again, and read what it holds.
    pub(crate) fn refresh(&mut self) {
        self.away = false;
        self.read = false;
    }

    pub(crate) async fn replaced(&self) {
        let sent = self.sent.get(&self.controller).copied();
        self.world.replaced(&self.controller, sent).await;
    }

    /// Reads what the database holds, once after each [`Journal::refresh`], and sends each event
    /// that it lacks. Where `waits` is false an answer is waited for only [`PATIENCE`], and none is
    /// needed.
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
            let resource = event.resource.as_ref();
            match self.world.append(&event.key, resource, cause).await {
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

    /// Takes `held`, all that the database holds, and has what it lacks, or has otherwise, sent
    /// again: before what is not sent, but for the controller's own event, which is last, so that
    /// nobody reads that it is settled before the resources that it speaks of. A resource that nothing
    /// marks is the locket's where `held` says so.
    fn compare(&mut self, held: Vec<(Position, Resource)>) {
        let ours = held
            .iter()
            .filter(|(_, resource)| resource.whose == Whose::Ours);
        let ours: BTreeSet<&Key> = ours.map(|(_, resource)| &resource.key).collect();
        let unsent = self.unsent.iter_mut();
        let unsent = unsent.filter_map(|event| event.resource.as_mut());
        for resource in unsent.chain(self.newest.values_mut()) {
            if resource.whose == Whose::Unmarked && ours.contains(&resource.key) {
                resource.whose = Whose::Ours;
            }
        }
        let unsent = self.unsent.iter().map(|event| event.key.clone());
        let unsent: BTreeSet<Key> = unsent.collect();
        let positions = held.iter();
        self.sent = positions
            .map(|(position, resource)| (resource.key.clone(), *position))
            .collect();
        let held = held
            .into_iter()
            .map(|(_, resource)| (resource.key.clone(), resource));
        let mut held: BTreeMap<Key, Resource> = held.collect();
        held.retain(|key, _| !unsent.contains(key));
        for (key, resource) in self.newest.iter().rev() {
            if unsent.contains(key) || held.get(key) == Some(resource) {
                continue;
            }
            let again = Unsent {
                key: key.clone(),
                resource: Some(resource.clone()),
                cause: None,
            };
            if *key == self.controller {
                self.unsent.push_back(again);
            } else {
                self.unsent.push_front(again);
            }
        }
        for (key, resource) in held {
            self.newest.entry(key).or_insert(resource);
        }
    }
}
