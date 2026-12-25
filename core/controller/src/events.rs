//! What a controller says of itself and of its resources, and the copy of that in the locket's log,
//! which follows once the database answers.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::future::pending;
use std::pin::pin;
use std::time::Duration;

use futures::future::{Either, select};
use locket::schema::database::{Database as _, Position, Put};
use locket::schema::resource::{At, Key, Resource, Stage};
use locket::schema::{Error, Event as _, Result};
use locket::{Database, Topic, sleep};
use tokio::sync::watch;

/// What a controller needs of the world besides the declarations: the log, and time.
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
        Database.append(&Resource::TOPIC, vec![put], cause).await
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

/// The time in which the database takes an event, or is asked again.
const AGAIN: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cause {
    /// The controller's own newest event when the event is sent.
    Own,
    Event(Position),
}

#[derive(Debug, Clone, PartialEq)]
struct Event {
    key: Key,
    /// `None` where the resource is gone.
    resource: Option<Resource>,
    /// What it results from, unless it ends a change that the event before it began.
    cause: Option<Cause>,
}

impl Event {
    fn fails(&self) -> bool {
        let stage = self.resource.as_ref().map(|resource| &resource.stage);
        matches!(stage, Some(Stage::Failing { .. } | Stage::Refused { .. }))
    }
}

/// The newest event of a controller and of each of its resources, since the controller started.
/// [`Events::send`] brings them to the log.
#[derive(Debug)]
pub(crate) struct Events {
    controller: Key,
    state: watch::Sender<State>,
}

#[derive(Debug, Default)]
struct State {
    newest: BTreeMap<Key, Resource>,
    /// What was recorded and is not sent, in order.
    unsent: VecDeque<Event>,
    /// Each place that the declaration has, and whether all that is there has an event. `None` before
    /// a declaration was read.
    places: Option<BTreeMap<String, bool>>,
}

/// What the log holds: the newest event of each key, and its position, if the log took it.
type Held = BTreeMap<Key, (Option<Position>, Resource)>;

impl Events {
    pub(crate) fn new(controller: Key) -> Events {
        Events {
            controller,
            state: watch::Sender::default(),
        }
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

    pub(crate) fn newest(&self, key: &Key) -> Option<Resource> {
        self.state.borrow().newest.get(key).cloned()
    }

    /// Returns the newest event of each key.
    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn all(&self) -> BTreeMap<Key, Resource> {
        self.state.borrow().newest.clone()
    }

    /// Returns why a resource is refused in the declaration of `serial`, if one is.
    pub(crate) fn refusal(&self, serial: u64) -> Option<String> {
        let state = self.state.borrow();
        let mut resources = state.newest.values().filter(|it| it.serial == serial);
        resources.find_map(|resource| match (&resource.key.resource, &resource.stage) {
            (Some(at), Stage::Refused { why, .. }) => Some(format!("{}: {why}", at.name)),
            _ => None,
        })
    }

    /// Records `resource` as the newest event of its key, unless the newest already says so. A failure
    /// that was not sent before it was over is not sent any more, so that nobody reads it as news.
    pub(crate) fn record(&self, resource: Resource, cause: Option<Cause>) {
        self.state.send_if_modified(|state| {
            let newest = state.newest.get(&resource.key);
            if newest.is_some_and(|newest| says(newest, &resource)) {
                return false;
            }
            let key = resource.key.clone();
            state.newest.insert(key.clone(), resource.clone());
            let is_over = |event: &Event| event.key == key && event.fails();
            state.unsent.retain(|event| !is_over(event));
            state.unsent.push_back(Event {
                key,
                resource: Some(resource),
                cause,
            });
            true
        });
    }

    /// Records that the declaration has `places` and no other.
    pub(crate) fn places<'a>(&self, places: impl Iterator<Item = &'a String>) {
        self.state.send_modify(|state| {
            let known = state.places.take().unwrap_or_default();
            let known = |place: &String| known.get(place).copied().unwrap_or_default();
            let places = places.map(|place| (place.clone(), known(place)));
            let places: BTreeMap<_, _> = places.collect();
            let kept = |key: &Key| place(key).is_none_or(|place| places.contains_key(place));
            state.newest.retain(|key, _| kept(key));
            state.places = Some(places);
        });
    }

    /// Records that `there` is all that exists in the place `at`.
    pub(crate) fn only(&self, at: &str, there: &BTreeSet<&Key>) {
        self.state.send_modify(|state| {
            let kept =
                |key: &Key| place(key).is_none_or(|place| place != at || there.contains(key));
            state.newest.retain(|key, _| kept(key));
            let known = state.places.get_or_insert_default();
            known.insert(at.to_owned(), true);
        });
    }

    /// Waits until `find` returns something of the state.
    async fn until<T>(&self, find: impl Fn(&State) -> Option<T>) -> T {
        let mut state = self.state.subscribe();
        loop {
            let found = find(&state.borrow_and_update());
            if let Some(found) = found {
                return found;
            }
            let changed = state.changed().await;
            changed.expect("the state is there as long as the events");
        }
    }

    /// Waits until `find` returns something of the newest event of `key`.
    pub(crate) async fn once<T>(&self, key: &Key, find: impl Fn(&Resource) -> Option<T>) -> T {
        self.until(|state| find(state.newest.get(key)?)).await
    }

    /// Brings the log to what is recorded, whenever the database answers.
    pub(crate) async fn send<W: World>(&self, world: &W) -> Infallible {
        loop {
            let held = match world.read(&self.controller).await {
                Ok(held) => held,
                Err(error) => {
                    if let Error::Reject(why) = error {
                        eprintln!("the events of `{}` are not read: {why}", self.controller);
                    }
                    world.sleep(AGAIN).await;
                    continue;
                }
            };
            let held = held.into_iter();
            let held = held.map(|(position, it)| (it.key.clone(), (Some(position), it)));
            let mut held: Held = held.collect();
            loop {
                let own = held.get(&self.controller).and_then(|own| own.0);
                let event = {
                    let next = pin!(self.until(|state| state.next(&held)));
                    let replaced = pin!(world.replaced(&self.controller, own));
                    match select(next, replaced).await {
                        Either::Left((event, _)) => event,
                        Either::Right(_) => break,
                    }
                };
                if !self.append(world, event, &mut held).await {
                    break;
                }
            }
        }
    }

    /// Appends `event`, unless the log, which holds `held`, already says so. Returns whether the database
    /// answered within [`AGAIN`].
    async fn append<W: World>(&self, world: &W, event: Event, held: &mut Held) -> bool {
        let Event {
            key,
            resource,
            cause,
        } = &event;
        let before = held.get(key);
        let known = before.zip(resource.as_ref());
        if !known.is_some_and(|((_, before), resource)| says(before, resource)) {
            let begun =
                |it: &Resource| matches!(it.stage, Stage::Making { .. } | Stage::Failing { .. });
            let begun = before.filter(|(_, before)| begun(before));
            let cause = match (begun, cause) {
                (Some((begun, _)), _) => *begun,
                (None, Some(Cause::Own)) => held.get(&self.controller).and_then(|own| own.0),
                (None, Some(Cause::Event(position))) => Some(*position),
                (None, None) => None,
            };
            let append = pin!(world.append(key, resource.as_ref(), cause));
            let position = match select(append, pin!(world.sleep(AGAIN))).await {
                Either::Left((Ok(position), _)) => Some(position),
                Either::Left((Err(Error::Reject(why)), _)) => {
                    eprintln!("the event of `{key}` was refused: {why}");
                    None
                }
                Either::Left((Err(Error::Retry(_)), rest)) => {
                    rest.await;
                    return false;
                }
                Either::Right(_) => return false,
            };
            match resource {
                Some(resource) => held.insert(key.clone(), (position, resource.clone())),
                None => held.remove(key),
            };
        }
        self.state.send_if_modified(|state| {
            let sent = state.unsent.pop_front_if(|unsent| *unsent == event);
            sent.is_some()
        });
        true
    }
}

impl State {
    /// Returns the next event for the log, which holds `held`: what was recorded, in order, and what
    /// else the log lacks, as where it was restored from an older copy, or has too much, as of a
    /// resource that went while the controller was stopped. The controller's own event comes after those,
    /// so that nobody reads that it is settled before the resources that it speaks of.
    fn next(&self, held: &Held) -> Option<Event> {
        let (mut newest, front) = (self.newest.iter(), self.unsent.front());
        let of_resource = front.filter(|event| event.key.resource.is_some());
        let waits = |key: &Key| self.unsent.iter().any(|event| event.key == *key);
        let mut gone = held
            .keys()
            .filter(|key| !self.newest.contains_key(key) && !waits(key));
        let gone = gone.find(|key| {
            let places = place(key).zip(self.places.as_ref());
            places.is_some_and(|(place, places)| *places.get(place).unwrap_or(&true))
        });
        let gone = gone.map(|key| (key, None));
        let lacks = newest.rfind(|(key, resource)| {
            let held = held.get(key);
            !held.is_some_and(|(_, held)| says(held, resource)) && !waits(key)
        });
        let lacks = lacks.map(|(key, resource)| (key, Some(resource.clone())));
        let (own, other) = match lacks {
            Some((key, _)) if key.resource.is_none() => (lacks, None),
            lacks => (None, lacks),
        };
        let event = |(key, resource): (&Key, Option<Resource>)| Event {
            key: key.clone(),
            resource,
            cause: None,
        };
        (of_resource.cloned())
            .or_else(|| gone.or(other).map(event))
            .or_else(|| front.cloned())
            .or_else(|| own.map(event))
    }
}

fn place(key: &Key) -> Option<&str> {
    key.resource.as_ref().map(|at| at.place.as_str())
}

/// Returns whether `event` says what `new` does: of a resource that stays settled as it is, there is no
/// event for each serial.
fn says(event: &Resource, new: &Resource) -> bool {
    let stays = new.key.resource.is_some() && new.stage == Stage::Settled;
    let serial = if stays { new.serial } else { event.serial };
    *new == Resource {
        serial,
        ..event.clone()
    }
}
