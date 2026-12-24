use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{Either, select};
use futures::{Stream, StreamExt as _};
use locket::schema::database::Position;
use locket::schema::declaration::{Declaration, Signed};
use locket::schema::resource::{self, Key, Resource, SILENT, Stage, Whose};
use locket::schema::setting::HOST;
use locket::schema::{Error, Name, Result};
use locket::{Declared, declarations, setting};
use serde::Serialize;
use serde_json::{Value, json};

use crate::journal::{Cause, Journal, Locket, World};
use crate::{Change, Controller, Permit, like, plan};

/// The time between two looks for what drifted.
pub const LOOK: Duration = Duration::from_secs(15 * 60);

/// The first wait after a failure, doubled with each further one up to [`LONGEST`].
const SHORTEST: Duration = Duration::from_secs(1);

const LONGEST: Duration = Duration::from_secs(5 * 60);

const ENDLESS: &str = "the declarations never end";

const UNCHANGED: &str = "it was made, and is found as it was before";

/// Why nothing [outside](Controller::OUTSIDE) a host changes before a deploy.
pub(crate) const UNDEPLOYED: &str = "it waits for the first `locket deploy`, which shows it";

/// Makes what the newest declaration says exists, with `controller`, for as long as the component
/// runs: the whole of its `wasi:cli/run`. A newer declaration ends what an older one began.
pub async fn run<M: Controller>(controller: M) -> locket::Result<Infallible> {
    let making = pin!(follow(&controller, &Locket, declarations(), setting(HOST)?));
    match select(making, pin!(controller.beside())).await {
        Either::Left((stopped, _)) => stopped,
        Either::Right((never, _)) => match never {},
    }
}

/// Returns what `controller`, one of its own, would do with the declaration whose encoding is
/// `body`: the whole of a component's `locket:controller/look`. The answer is the event of each
/// resource at the stage that [`run`] would first give it. Where that is not all, the controller's own
/// event is part of it and says why: failing where something is not known yet, and refused where a
/// place refuses to be read.
pub async fn look<M: Controller>(controller: M, body: Vec<u8>) -> Result<Vec<Vec<u8>>> {
    let declaration: Declaration = locket::schema::decode(&body)
        .map_err(|error| Error::Reject(format!("the declaration does not decode: {error}")))?;
    let newest = declarations().next().await.expect(ENDLESS)?;
    let declared = Declared {
        envelope: Signed::draft(&declaration, Some(&newest.envelope), newest.envelope.format)
            .envelope,
        declaration: Arc::new(declaration),
    };
    let mut following = Following::new(&controller, &Locket, setting(HOST)?);
    let resources = following.look(&declared).await;
    Ok(resources.iter().map(locket::schema::encode).collect())
}

pub(crate) async fn follow<M: Controller, W: World, E>(
    controller: &M,
    world: &W,
    mut declarations: impl Stream<Item = Result<Arc<Declared>, E>> + Unpin,
    host: Name,
) -> Result<Infallible, E> {
    let mut following = Following::new(controller, world, host);
    let mut newest = declarations.next().await.expect(ENDLESS)?;
    loop {
        let newer = {
            let making = pin!(following.make(&newest));
            match select(declarations.next(), making).await {
                Either::Left((newer, _)) => newer.expect(ENDLESS)?,
                Either::Right((never, _)) => match never {},
            }
        };
        newest = newer;
    }
}

pub(crate) struct Following<'a, M, W> {
    controller: &'a M,
    journal: Journal<'a, W>,
    /// Why each place that cannot be read refuses.
    unread: BTreeMap<String, String>,
}

/// What a pass serves. A look for what drifted has no cause.
struct Pass<'a> {
    serial: u64,
    /// Whether each change is refused, as nobody was shown it.
    refuses: bool,
    /// Each resource that may lose what cannot be made again.
    losing: &'a BTreeSet<Key>,
    cause: Option<Cause>,
}

impl Pass<'_> {
    fn of<M: Controller>(declared: &Declared) -> Pass<'_> {
        Pass {
            serial: declared.envelope.serial,
            refuses: M::OUTSIDE && declared.declaration.undeployed(),
            losing: &declared.declaration.losing,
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
    pub(crate) fn new(controller: &'a M, world: &'a W, host: Name) -> Following<'a, M, W> {
        let own = Key {
            host,
            controller: M::NAME,
            resource: None,
        };
        Following {
            controller,
            journal: Journal::new(world, own),
            unread: BTreeMap::new(),
        }
    }

    /// Returns what the first pass for `declared` would do, and makes and records nothing.
    pub(crate) async fn look(&mut self, declared: &Declared) -> Vec<Resource> {
        let read = self.journal.sync(false).await;
        let read = read.is_ok() && !self.journal.is_away();
        let mut resources = Vec::new();
        let (mut unknown, mut refused) = (None, None);
        let pass = Pass::of::<M>(declared);
        match self.controller.wanted(declared).await {
            Err(Error::Retry(why)) => drop(unknown.get_or_insert(why)),
            Err(Error::Reject(why)) => refused = Some(why),
            Ok(wanted) => {
                resources.extend(self.left(&wanted, pass.serial));
                for (place, wanted) in &wanted {
                    let named = |why| format!("{place}: {why}");
                    match self.planned(place, wanted, &pass).await {
                        Ok(planned) => resources.extend(planned.into_iter().map(|it| it.resource)),
                        Err(Error::Reject(why)) => drop(refused.get_or_insert(named(why))),
                        Err(Error::Retry(why)) => drop(unknown.get_or_insert(named(why))),
                    }
                }
            }
        }
        // What a place says goes before that the database says nothing.
        let unknown = unknown.or_else(|| (!read).then(|| SILENT.to_owned()));
        let own = match (refused, unknown) {
            (Some(why), _) => Some(self.own(pass.serial, |change| Stage::Refused(change, why))),
            (None, Some(why)) => Some(self.own(pass.serial, |change| Stage::Failing(change, why))),
            (None, None) => None,
        };
        resources.extend(own);
        resources
    }

    /// Makes what `declared` wants, and looks again every [`LOOK`] and at each change of what it
    /// read, and sooner where a place could not be read or the database has not taken every event.
    async fn make(&mut self, declared: &Declared) -> Infallible {
        let mut pass = Pass::of::<M>(declared);
        let serial = pass.serial;
        self.say(serial, Stage::Making);
        pass.cause = Some(Cause::Own(self.journal.controller().clone()));
        let mut short = SHORTEST;
        loop {
            let mut todo = None;
            let mut wait = SHORTEST;
            while let Err(failed) = self.pass(declared, &pass, &mut todo).await {
                self.say(serial, |change| Stage::Failing(change, failed));
                if let Some(changed) = self.wait(wait).await {
                    pass.cause = Some(Cause::Event(changed));
                    todo = None;
                    wait = SHORTEST;
                } else {
                    wait = LONGEST.min(wait * 2);
                }
            }
            let refused = self.refusal(serial);
            self.say(serial, |change| match refused {
                Some(why) => Stage::Refused(change, why),
                None => Stage::Settled,
            });
            self.journal.refresh();
            let synced = self.journal.sync(M::WAITS).await;
            let sent = synced.is_ok() && self.journal.is_sent();
            let time = if sent && self.unread.is_empty() {
                short = SHORTEST;
                LOOK
            } else {
                let time = short;
                short = LONGEST.min(short * 2);
                time
            };
            pass.cause = self.wait(time).await.map(Cause::Event);
        }
    }

    /// Waits `time`, until the database is another one, or until what the controller read has
    /// changed, and returns the place of the event that says that.
    async fn wait(&self, time: Duration) -> Option<Position> {
        let slept = pin!(self.journal.world().sleep(time));
        let replaced = pin!(self.journal.replaced());
        match select(select(slept, replaced), pin!(self.controller.changed())).await {
            Either::Left(_) => None,
            Either::Right((changed, _)) => Some(changed),
        }
    }

    fn refusal(&self, serial: u64) -> Option<String> {
        let unread = self.unread.iter().next();
        let unread = unread.map(|(place, why)| format!("{place}: {why}"));
        let mut resources = self.journal.resources();
        unread.or_else(|| {
            resources.find_map(|(at, resource)| match &resource.stage {
                Stage::Refused(_, why) if resource.serial == serial => {
                    Some(format!("{}: {why}", at.name))
                }
                _ => None,
            })
        })
    }

    fn say(&mut self, serial: u64, stage: impl FnOnce(resource::Change) -> Stage) {
        let own = self.own(serial, stage);
        self.journal.record(own, None);
    }

    fn own(&self, serial: u64, stage: impl FnOnce(resource::Change) -> Stage) -> Resource {
        let change = resource::Change {
            from: None,
            to: Some(json!({ "declaration": serial }).to_string()),
            ..resource::Change::default()
        };
        Resource {
            key: self.journal.controller().clone(),
            serial,
            found: None,
            outputs: BTreeMap::new(),
            whose: Whose::Ours,
            stage: stage(change),
        }
    }

    /// Returns the event of each resource that is left, as `wanted` no longer has its place: of each that
    /// the locket made, or was making.
    fn left(&self, wanted: &BTreeMap<String, M::Wanted>, serial: u64) -> Vec<Resource> {
        let resources = self.journal.resources();
        let resources = resources.filter(|(at, resource)| {
            let made = resource.found.is_some()
                || matches!(resource.stage, Stage::Making(_) | Stage::Failing(..));
            let left = matches!(resource.stage, Stage::Left(_));
            !wanted.contains_key(&at.place) && resource.whose == Whose::Ours && made && !left
        });
        let left = resources.map(|(at, resource)| Resource {
            serial,
            stage: Stage::Left(M::remains(&at.name).map(str::to_owned)),
            ..resource.clone()
        });
        left.collect()
    }

    /// Says what is left in each place that `declared` no longer has, and forgets what else was there.
    /// Makes what it wants in each place of `todo`, all where that is `None`, and keeps there
    /// those that failed for now. A place that refuses to be read waits until the next look, which
    /// comes soon.
    async fn pass(
        &mut self,
        declared: &Declared,
        pass: &Pass<'_>,
        todo: &mut Option<BTreeSet<String>>,
    ) -> Result<(), String> {
        self.journal.refresh();
        let synced = self.journal.sync(M::WAITS).await;
        synced.map_err(|error| error.to_string())?;
        self.unread.clear();
        let wanted = match self.controller.wanted(declared).await {
            Ok(wanted) => wanted,
            Err(Error::Retry(why)) => return Err(why),
            Err(Error::Reject(why)) => {
                self.unread.insert(M::NAME.to_string(), why);
                return Ok(());
            }
        };
        for resource in self.left(&wanted, pass.serial) {
            self.journal.record(resource, pass.cause.as_ref());
        }
        let others = self.journal.resources().filter(|(at, resource)| {
            !wanted.contains_key(&at.place) && !matches!(resource.stage, Stage::Left(_))
        });
        let others: Vec<Key> = others.map(|(_, resource)| resource.key.clone()).collect();
        for key in others {
            self.journal.remove(&key, None);
        }
        let places = todo.take();
        let places = places.unwrap_or_else(|| wanted.keys().cloned().collect());
        let mut failures = BTreeMap::new();
        for (place, wanted) in wanted.iter().filter(|(place, _)| places.contains(*place)) {
            match self.place(place, wanted, pass).await {
                Ok(()) => {}
                Err(Error::Retry(why)) => drop(failures.insert(place.clone(), why)),
                Err(Error::Reject(why)) => drop(self.unread.insert(place.clone(), why)),
            }
        }
        let Some((place, why)) = failures.first_key_value() else {
            return Ok(());
        };
        let failure = format!("{place}: {why}");
        *todo = Some(failures.into_keys().collect());
        Err(failure)
    }

    /// Returns what is to be done about each resource in `place`, the changes last and in order.
    async fn planned(
        &self,
        place: &str,
        wanted: &M::Wanted,
        pass: &Pass<'_>,
    ) -> Result<Vec<Planned<M::Step>>> {
        let known = self.journal.at(place);
        let known = known.filter(|(_, resource)| {
            resource.whose == Whose::Ours && !matches!(resource.stage, Stage::Left(_))
        });
        let known = known.map(|(name, _)| name.to_owned()).collect();
        let mut found = self.controller.find(place, wanted, &known).await?;
        let mut changes = plan::<M>(wanted, &mut found, &known);
        if pass.refuses {
            let refused = changes.into_iter().map(|change| change.refused(UNDEPLOYED));
            changes = refused.collect();
        }
        let changes: Vec<Change<M::Step>> = changes
            .into_iter()
            .map(|change| {
                let key = self.journal.key(place, &change.resource);
                match &change.loses {
                    Some(what) if !pass.losing.contains(&key) => {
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
                    let written = written(&change, shown.as_ref());
                    match change.steps {
                        Ok(steps) => (Stage::Making(written), steps),
                        Err(why) => (Stage::Refused(written, why), Vec::new()),
                    }
                }
            };
            let resource = Resource {
                key: self.journal.key(place, &name),
                serial: pass.serial,
                found: shown.as_ref().map(Value::to_string),
                outputs: there.map(|found| found.outputs.clone()).unwrap_or_default(),
                whose: there.map_or(Whose::Ours, |found| found.whose),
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
        let cause = pass.cause.as_ref();
        let mut made: Vec<(String, resource::Change)> = Vec::new();
        // Each resource whose change was refused here, after steps that may have changed what is
        // found.
        let mut refused = BTreeSet::new();
        loop {
            let planned = self.planned(place, wanted, pass).await?;
            let there: BTreeSet<&Key> = planned
                .iter()
                .map(|planned| &planned.resource.key)
                .collect();
            let gone = self.journal.at(place).map(|(_, resource)| &resource.key);
            let gone: Vec<Key> = gone.filter(|key| !there.contains(key)).cloned().collect();
            for key in gone {
                self.journal.remove(&key, cause);
            }
            let mut again = false;
            let mut failed = None;
            for Planned {
                name,
                resource,
                steps,
            } in planned
            {
                let Stage::Making(change) = resource.stage.clone() else {
                    self.journal.record(resource, cause);
                    continue;
                };
                let at = |stage| Resource {
                    stage,
                    ..resource.clone()
                };
                let newest = self.journal.newest(&resource.key);
                let newest = newest.filter(|newest| newest.serial == pass.serial);
                let newest = newest.map(|newest| newest.stage.clone());
                match newest {
                    Some(Stage::Refused(before, why))
                        if before == change
                            || before.to == change.to && refused.contains(&name) =>
                    {
                        self.journal.record(at(Stage::Refused(change, why)), cause);
                        continue;
                    }
                    _ if made
                        .iter()
                        .any(|made| (&made.0, &made.1) == (&name, &change)) =>
                    {
                        failed.get_or_insert(format!("{name}: {UNCHANGED}"));
                        let failing = Stage::Failing(change, UNCHANGED.to_owned());
                        self.journal.record(at(failing), cause);
                        continue;
                    }
                    Some(Stage::Failing(failing, _)) if failing == change => {}
                    _ => self.journal.record(resource.clone(), cause),
                }
                self.journal.sync(M::WAITS).await?;
                match self.steps(place, &steps).await {
                    Ok(()) => {
                        made.push((name, change));
                        again = true;
                    }
                    Err(Error::Retry(why)) => {
                        failed.get_or_insert(format!("{name}: {why}"));
                        self.journal.record(at(Stage::Failing(change, why)), None);
                    }
                    Err(Error::Reject(why)) => {
                        self.journal.record(at(Stage::Refused(change, why)), None);
                        refused.insert(name);
                        again = true;
                    }
                }
            }
            self.journal.sync(M::WAITS).await?;
            if let Some(why) = failed {
                return Err(Error::Retry(why));
            }
            if !again {
                return Ok(());
            }
        }
    }

    async fn steps(&self, place: &str, steps: &[M::Step]) -> Result<()> {
        for step in steps {
            self.controller.make(place, step, &Permit(())).await?;
        }
        Ok(())
    }
}

fn written<S>(change: &Change<S>, state: Option<&Value>) -> resource::Change {
    let from = state.map(|state| match &change.to {
        Some(to) => like(state, to),
        None => state.clone(),
    });
    resource::Change {
        from: from.map(|from| from.to_string()),
        to: change.to.as_ref().map(Value::to_string),
        loses: change.loses.clone(),
        restarts: change.restarts.clone(),
    }
}

fn state(state: &impl Serialize) -> Result<Value> {
    serde_json::to_value(state)
        .map_err(|error| Error::Reject(format!("a state does not serialize: {error}")))
}
