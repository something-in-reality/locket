use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::pin::pin;
use std::sync::OnceLock;
use std::time::Duration;

use futures::future::{Either, join_all, select};
use futures::{Stream, StreamExt as _};
use locket::controller::{Change as Told, Part, Plan};
use locket::schema::database::Position;
use locket::schema::resource::{self, Key, Resource, Stage};
use locket::schema::setting::{COMPONENT, HOST, VERSION};
use locket::schema::{Error, Name, Result};
use locket::{parts, setting};
use serde::Serialize;
use serde_json::{Value, json};

use crate::events::{Cause, Events, Locket, World};
use crate::{Change, Controller, Facts, Permit, like, plan};

/// The time between two looks for what drifted.
pub const LOOK: Duration = Duration::from_secs(15 * 60);

/// The first wait after a failure, doubled with each further one up to [`LONGEST`].
const SHORTEST: Duration = Duration::from_secs(1);

const LONGEST: Duration = Duration::from_secs(5 * 60);

const ENDLESS: &str = "the parts never end";

const ANOTHER: &str =
    "the declaration is written for another version, which comes with the host's next system";

const OTHERWISE: &str = "it was made, and is found otherwise";

/// The events of the controller that the component runs, of which there is one. All calls of the component's
/// exports share them, as a `static`: each call has thread-locals of its own.
static EVENTS: OnceLock<Events> = OnceLock::new();

fn events() -> locket::Result<&'static Events> {
    let own = own(setting(HOST)?, setting(COMPONENT)?);
    Ok(EVENTS.get_or_init(|| Events::new(own)))
}

/// Waits until `find` returns something of the newest event of the resource `name` in `place`, one of
/// the controller that the component [runs](run).
pub async fn until<T>(
    place: &str,
    name: &str,
    find: impl Fn(&Resource) -> Option<T>,
) -> locket::Result<T> {
    let events = events()?;
    Ok(events.once(&events.key(place, name), find).await)
}

/// Makes what the newest declaration says exists, with `controller`, for as long as the component
/// runs: the whole of its `wasi:cli/run`. A newer declaration ends what an older one began. It
/// waits for no database: the log has each event once that answers. `beside` is what else the
/// component does meanwhile.
pub async fn run<M: Controller>(
    controller: M,
    beside: impl Future<Output = Infallible>,
) -> locket::Result<Infallible> {
    let events = events()?;
    let version = setting(VERSION)?;
    let mut following = Following::new(&controller, &Locket, events, version);
    let parts = pin!(parts());
    let making = pin!(following.follow(parts));
    match select(making, pin!(beside)).await {
        Either::Left((stopped, _)) => stopped,
        Either::Right((never, _)) => match never {},
    }
}

/// Returns what `controller`, one of its own, would do with `part`: the whole of a component's
/// `locket:controller/look`. The answer has each resource at the stage that [`run`] would first give it. A
/// change that did not succeed before is failing, with why, or refused where that was for the same
/// declaration.
pub async fn look<M: Controller>(controller: M, part: Part) -> Result<Plan> {
    let following = Following::new(&controller, &Locket, events()?, setting(VERSION)?);
    Ok(following.look(&part).await)
}

/// Returns the key of the own event of `controller` on `host`.
pub(crate) fn own(host: Name, controller: Name) -> Key {
    Key {
        host,
        controller,
        resource: None,
    }
}

pub(crate) struct Following<'a, M: Controller, W> {
    controller: &'a M,
    world: &'a W,
    events: &'a Events,
    /// The version of the component.
    version: String,
    facts: Facts,
    /// What the declaration was last found to want in each place.
    wanted: Option<BTreeMap<String, M::Wanted>>,
}

/// What a pass serves. A look for what drifted has no cause.
struct Pass<'a> {
    serial: u64,
    /// Each resource, as `<place>/<name>`, that may lose what cannot be made again.
    losing: &'a [String],
    cause: Option<Cause>,
}

impl Pass<'_> {
    fn of(part: &Part) -> Pass<'_> {
        Pass {
            serial: part.serial,
            losing: &part.losing,
            cause: None,
        }
    }
}

struct Planned<S> {
    name: String,
    resource: Resource,
    steps: Vec<S>,
}

impl<'a, M: Controller, W: World> Following<'a, M, W> {
    pub(crate) fn new(
        controller: &'a M,
        world: &'a W,
        events: &'a Events,
        version: String,
    ) -> Self {
        Following {
            controller,
            world,
            events,
            version,
            facts: Facts::default(),
            wanted: None,
        }
    }

    /// Makes each of `parts`, and brings what it says of that to the log.
    pub(crate) async fn follow<E>(
        &mut self,
        mut parts: impl Stream<Item = Result<Part, E>> + Unpin,
    ) -> Result<Infallible, E> {
        let (events, world) = (self.events, self.world);
        let mut sending = pin!(events.send(world));
        let mut newest = parts.next().await.expect(ENDLESS)?;
        loop {
            let newer = {
                let making = pin!(self.make(&newest));
                let working = select(making, sending.as_mut());
                match select(parts.next(), working).await {
                    Either::Left((newer, _)) => newer.expect(ENDLESS)?,
                    Either::Right((Either::Left((never, _)) | Either::Right((never, _)), _)) => {
                        match never {}
                    }
                }
            };
            newest = newer;
        }
    }

    /// Returns what `part` wants in each place, or `retry` where it is written for another version of the
    /// component, which the next one replaces once the host has switched.
    async fn wanted(&self, part: &Part) -> Result<BTreeMap<String, M::Wanted>> {
        if !part.is_for(&self.version) {
            return Err(Error::Retry(ANOTHER.to_owned()));
        }
        self.controller.wanted(part, &self.facts).await
    }

    /// Returns what the first pass for `part` would do, with what became of the same change before, and
    /// makes and records nothing.
    pub(crate) async fn look(&self, part: &Part) -> Plan {
        let mut changes = Vec::new();
        let (mut unknown, mut refused) = (None, None);
        let pass = Pass::of(part);
        match self.wanted(part).await {
            Err(Error::Retry(why)) => unknown = Some(why),
            Err(Error::Reject(why)) => refused = Some(why),
            Ok(wanted) => {
                let planned = wanted.iter().map(async |(place, wanted)| {
                    let planned = async {
                        let opened = self.controller.open(place).await?;
                        self.planned(place, &opened, wanted, &pass).await
                    };
                    let planned = planned.await;
                    (place, planned)
                });
                for (place, planned) in join_all(planned).await {
                    let named = |why| format!("{place}: {why}");
                    match planned {
                        Ok(planned) => {
                            let planned = planned.into_iter().filter_map(|planned| {
                                let Resource { key, stage, .. } = self.tried(planned.resource);
                                Some(Told::new(key.resource?, stage))
                            });
                            changes.extend(planned);
                        }
                        Err(Error::Reject(why)) => drop(refused.get_or_insert(named(why))),
                        Err(Error::Retry(why)) => drop(unknown.get_or_insert(named(why))),
                    }
                }
            }
        }
        let refused = refused.map(Error::Reject);
        Plan {
            changes,
            lacks: refused.or(unknown.map(Error::Retry)),
        }
    }

    /// Returns `planned`, with why its change did not succeed if it was tried before.
    fn tried(&self, planned: Resource) -> Resource {
        let Stage::Making { change } = &planned.stage else {
            return planned;
        };
        let newest = self.events.newest(&planned.key);
        let newest = newest.filter(|newest| newest.stage.change() == Some(change));
        let change = change.clone();
        let stage = match newest.map(|newest| (newest.serial, newest.stage)) {
            Some((serial, Stage::Refused { why, .. })) if serial == planned.serial => {
                Stage::Refused { change, why }
            }
            Some((_, Stage::Failing { why, .. } | Stage::Refused { why, .. })) => {
                Stage::Failing { change, why }
            }
            _ => return planned,
        };
        Resource { stage, ..planned }
    }

    /// Makes what `part` wants, and looks again every [`LOOK`], once a newer fact has it want
    /// something else, and sooner while a pass fails.
    async fn make(&mut self, part: &Part) -> Infallible {
        let mut pass = Pass::of(part);
        let serial = pass.serial;
        self.say(serial, |change| Stage::Making { change });
        pass.cause = Some(Cause::Own);
        let mut backoff = SHORTEST;
        loop {
            let made = self.pass(part, &pass).await;
            let refusal = self.events.refusal(serial);
            self.say(serial, |change| match (&made, refusal) {
                (Err(Error::Retry(why)), _) => Stage::Failing {
                    change,
                    why: why.clone(),
                },
                (Err(Error::Reject(why)), _) => Stage::Refused {
                    change,
                    why: why.clone(),
                },
                (Ok(()), Some(why)) => Stage::Refused { change, why },
                (Ok(()), None) => Stage::Settled,
            });
            let time = if made.is_ok() { LOOK } else { backoff };
            let changed = self.wait(part, time).await;
            if made.is_ok() || changed.is_some() {
                backoff = SHORTEST;
                pass.cause = changed.map(Cause::Event);
            } else {
                backoff = LONGEST.min(backoff * 2);
            }
        }
    }

    /// Waits `time`, or until a newer fact has `part` want something else, and returns the position
    /// of that fact.
    async fn wait(&self, part: &Part, time: Duration) -> Option<Position> {
        let mut slept = pin!(self.world.sleep(time));
        loop {
            let changed = pin!(self.facts.changed());
            let Either::Right((changed, _)) = select(slept.as_mut(), changed).await else {
                return None;
            };
            let wanted = self.wanted(part).await.ok();
            if wanted.is_none() || wanted != self.wanted {
                return Some(changed);
            }
        }
    }

    fn say(&mut self, serial: u64, stage: impl FnOnce(resource::Change) -> Stage) {
        let own = self.own(serial, stage);
        self.events.record(own, None);
    }

    fn own(&self, serial: u64, stage: impl FnOnce(resource::Change) -> Stage) -> Resource {
        let change = resource::Change {
            from: None,
            to: Some(json!({ "declaration": serial }).to_string()),
            ..resource::Change::default()
        };
        Resource {
            key: self.events.controller().clone(),
            serial,
            found: None,
            ours: true,
            stage: stage(change),
        }
    }

    /// Makes what `part` wants in each place, and returns the first failure once every other place is
    /// made: one that may pass, before one that refuses the place.
    async fn pass(&mut self, part: &Part, pass: &Pass<'_>) -> Result<()> {
        self.wanted = None;
        let wanted = self.wanted(part).await?;
        self.events.places(wanted.keys());
        let mut failed = Ok(());
        for (place, wanted) in &wanted {
            let Err(error) = self.place(place, wanted, pass).await else {
                continue;
            };
            let named = |why| format!("{place}: {why}");
            match (&failed, error) {
                (Ok(()) | Err(Error::Reject(_)), Error::Retry(why)) => {
                    failed = Err(Error::Retry(named(why)));
                }
                (Ok(()), Error::Reject(why)) => failed = Err(Error::Reject(named(why))),
                _ => {}
            }
        }
        self.wanted = Some(wanted);
        failed
    }

    /// Returns what is to be done about each resource in `place`, which is `opened`, the changes last and in
    /// order.
    async fn planned(
        &self,
        place: &str,
        opened: &M::Place,
        wanted: &M::Wanted,
        pass: &Pass<'_>,
    ) -> Result<Vec<Planned<M::Step>>> {
        let found = self.controller.find(opened, wanted).await?;
        let changes = plan::<M>(wanted, &found);
        let changes: Vec<Change<M::State, M::Step>> = changes
            .into_iter()
            .map(|change| {
                let named = format!("{place}/{}", change.resource);
                match &change.loses {
                    Some(what) if !pass.losing.contains(&named) => {
                        let why =
                            format!("{what} would go with it, and nobody named that in the deploy");
                        change.refused(why)
                    }
                    _ => change,
                }
            })
            .collect();
        let changed: BTreeSet<String> = changes
            .iter()
            .map(|change| change.resource.clone())
            .collect();
        let settled = found.keys().filter(|name| !changed.contains(*name));
        let settled = settled.map(|name| (name.clone(), None));
        let changes = changes.into_iter();
        let changes = changes.map(|change| (change.resource.clone(), Some(change)));
        let planned = settled.chain(changes).map(|(name, change)| {
            let there = found.get(&name);
            let shown = there.map(|found| state(&found.state)).transpose()?;
            let (stage, steps) = match change {
                None => (Stage::Settled, Vec::new()),
                Some(change) => {
                    let written = written(&change, shown.as_ref())?;
                    match change.steps {
                        Ok(steps) => (Stage::Making { change: written }, steps),
                        Err(why) => (
                            Stage::Refused {
                                change: written,
                                why,
                            },
                            Vec::new(),
                        ),
                    }
                }
            };
            let resource = Resource {
                key: self.events.key(place, &name),
                serial: pass.serial,
                found: shown.as_ref().map(Value::to_string),
                ours: there.is_none_or(|found| found.ours),
                stage,
            };
            Ok(Planned {
                name,
                resource,
                steps,
            })
        });
        planned.collect()
    }

    /// Makes `wanted` in `place`, until a plan has nothing left to make but what is refused, and
    /// returns the first failure once every other resource is made.
    async fn place(&mut self, place: &str, wanted: &M::Wanted, pass: &Pass<'_>) -> Result<()> {
        let cause = pass.cause;
        // Each resource whose change was refused here, after steps that may have changed what is
        // found.
        let mut refused = BTreeSet::new();
        // What each resource was made to be here.
        let mut made: BTreeMap<String, Option<String>> = BTreeMap::new();
        let opened = self.controller.open(place).await?;
        loop {
            let planned = self.planned(place, &opened, wanted, pass).await?;
            let there: BTreeSet<&Key> = planned
                .iter()
                .map(|planned| &planned.resource.key)
                .collect();
            self.events.only(place, &there);
            let mut again = false;
            let mut failed = None;
            for Planned {
                name,
                resource,
                steps,
            } in planned
            {
                let Stage::Making { change } = resource.stage.clone() else {
                    self.events.record(resource, cause);
                    continue;
                };
                let at = |stage| Resource {
                    stage,
                    ..resource.clone()
                };
                let newest = self.events.newest(&resource.key);
                let newest = newest.filter(|newest| newest.serial == pass.serial);
                match newest.map(|newest| newest.stage) {
                    Some(Stage::Refused {
                        change: before,
                        why,
                    }) if before == change || before.to == change.to && refused.contains(&name) => {
                        self.events
                            .record(at(Stage::Refused { change, why }), cause);
                        continue;
                    }
                    _ if made.get(&name) == Some(&change.to) => {
                        failed.get_or_insert(format!("{name}: {OTHERWISE}"));
                        let failing = Stage::Failing {
                            change,
                            why: OTHERWISE.to_owned(),
                        };
                        self.events.record(at(failing), cause);
                        continue;
                    }
                    Some(Stage::Failing {
                        change: failing, ..
                    }) if failing == change => {}
                    _ => self.events.record(resource.clone(), cause),
                }
                match self.steps(&opened, &steps).await {
                    Ok(()) => {
                        made.insert(name, change.to);
                        again = true;
                    }
                    Err(Error::Retry(why)) => {
                        failed.get_or_insert(format!("{name}: {why}"));
                        self.events.record(at(Stage::Failing { change, why }), None);
                    }
                    Err(Error::Reject(why)) => {
                        self.events.record(at(Stage::Refused { change, why }), None);
                        refused.insert(name);
                        again = true;
                    }
                }
            }
            if let Some(why) = failed {
                return Err(Error::Retry(why));
            }
            if !again {
                return Ok(());
            }
        }
    }

    async fn steps(&self, place: &M::Place, steps: &[M::Step]) -> Result<()> {
        for step in steps {
            self.controller.make(place, step, &Permit(())).await?;
        }
        Ok(())
    }
}

/// Returns `change` of a resource that is found as `from`, as it is published.
fn written<T: Serialize, S>(
    change: &Change<T, S>,
    from: Option<&Value>,
) -> Result<resource::Change> {
    let to = change.to.as_ref().map(state).transpose()?;
    let from = from.map(|from| match &to {
        Some(to) => like(from, to),
        None => from.clone(),
    });
    Ok(resource::Change {
        from: from.map(|from| from.to_string()),
        to: to.map(|to| to.to_string()),
        loses: change.loses.clone(),
        restarts: change.restarts.clone(),
    })
}

fn state(state: &impl Serialize) -> Result<Value> {
    serde_json::to_value(state)
        .map_err(|error| Error::Reject(format!("a state does not serialize: {error}")))
}
