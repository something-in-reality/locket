//! The loop that every controller runs: [`run`].

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{Either, select};
use futures::{Stream, StreamExt as _};
use locket::schema::database::Position;
use locket::schema::declaration::{Declaration, Signed};
use locket::schema::setting::HOST;
use locket::schema::thing::{self, Key, Stage, Thing, Whose};
use locket::schema::{Error, Name, Result};
use locket::{Declared, declarations, setting};
use serde::Serialize;
use serde_json::{Value, json};

use crate::journal::{Cause, Journal, Locket, World};
use crate::{Change, Controller, Permit, like, plan};

/// The time between two looks for what drifted.
pub const LOOK: Duration = Duration::from_secs(15 * 60);

/// The wait after the first pass that fails, or that leaves something unread or unsent, doubled with each
/// further one up to [`LONGEST`].
const SHORTEST: Duration = Duration::from_secs(1);

/// The longest wait after a failure.
const LONGEST: Duration = Duration::from_secs(5 * 60);

/// The invariant of following the declarations: their stream never ends.
const ENDLESS: &str = "the declarations never end";

/// Why a change that was made is made again.
const UNCHANGED: &str = "it was made, and is found as it was before";

/// Why nothing [outside](Controller::OUTSIDE) a host changes from a declaration that is
/// [undeployed](Declaration::undeployed).
pub(crate) const UNDEPLOYED: &str = "it waits for the first `locket deploy`, which shows it";

/// What a [`look`] does not know where the database does not answer.
pub(crate) const SILENT: &str =
    "the database does not answer, and only it says what was made before";

/// Makes what the newest declaration says exists, with `controller`, for as long as the component
/// runs: the whole of its `wasi:cli/run`. A newer declaration ends what an older one began.
///
/// # Errors
///
/// Returns the error of a setting that the kernel sets, or of the kernel where it does not answer
/// which declaration is the newest.
///
/// # Panics
///
/// Never panics: the declarations never end.
pub async fn run<M: Controller>(controller: M) -> locket::Result<Infallible> {
    follow(&controller, &Locket, declarations(), setting(HOST)?).await
}

/// Returns what `controller` would do with the declaration whose encoding is `body`: the whole of a
/// component's `locket:controller/look`. Nothing is made or published.
///
/// The answer is the encoding of the event of each thing, at the stage that [`run`] would first give it:
/// [`Stage::Settled`] where nothing changes, [`Stage::Making`] with the change, or [`Stage::Refused`]. It
/// is found and planned as [`run`] does, so also in each place that a declaration had and this one does
/// not. The controller's own event is part of the answer where the answer is not all of it, and
/// says why: [`Stage::Failing`] where something is not known yet, and [`Stage::Refused`] where a
/// place refuses to be read.
///
/// `controller` is one of its own, so that the one that [runs](run) keeps what it has read.
///
/// # Errors
///
/// Returns [`Error::Reject`] for a body that does not decode, and the error of the setting or of the
/// declarations that the kernel does not answer.
///
/// # Panics
///
/// Never panics: the declarations never end.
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
    let things = following.look(&declared).await;
    Ok(things.iter().map(locket::schema::encode).collect())
}

/// Runs `controller` on `host` in `world`, for each of `declarations` ([`run`]).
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

/// A controller as it follows the declarations.
pub(crate) struct Following<'a, M, W> {
    controller: &'a M,
    journal: Journal<'a, W>,
    /// Why each place that cannot be read refuses.
    unread: BTreeMap<String, String>,
}

/// What a pass serves: the declaration of a serial, and what caused it. A look for what drifted has
/// no cause.
struct Pass {
    serial: u64,
    /// Whether each change is refused, as nobody was shown it ([`UNDEPLOYED`]).
    refuses: bool,
    cause: Option<Cause>,
}

impl Pass {
    /// Returns the pass of `M` that nothing but `declared` caused.
    fn of<M: Controller>(declared: &Declared) -> Pass {
        Pass {
            serial: declared.envelope.serial,
            refuses: M::OUTSIDE && declared.declaration.undeployed(),
            cause: None,
        }
    }
}

/// What is to be done about a thing.
struct Planned<S> {
    /// The thing's name.
    name: String,
    /// Its event: [`Stage::Settled`], [`Stage::Making`] or [`Stage::Refused`].
    thing: Thing,
    /// The steps of the change that it is to be made.
    steps: Vec<S>,
}

impl<'a, M: Controller, W: World> Following<'a, M, W> {
    pub(crate) fn new(controller: &'a M, world: &'a W, host: Name) -> Following<'a, M, W> {
        let own = Key {
            host,
            controller: M::NAME,
            thing: None,
        };
        Following {
            controller,
            journal: Journal::new(world, own),
            unread: BTreeMap::new(),
        }
    }

    /// Returns what the first pass for `declared` would do ([`look`]), and makes and records nothing.
    pub(crate) async fn look(&mut self, declared: &Declared) -> Vec<Thing> {
        let read = self.journal.sync(false).await;
        let read = read.is_ok() && !self.journal.is_away();
        let mut things = Vec::new();
        let mut unknown = (!read).then(|| SILENT.to_owned());
        let mut refused = None;
        let pass = Pass::of::<M>(declared);
        match self.controller.wanted(declared).await {
            Err(Error::Retry(why)) => drop(unknown.get_or_insert(why)),
            Err(Error::Reject(why)) => refused = Some(why),
            Ok(wanted) => {
                for place in self.places(&wanted) {
                    let wanted = wanted.get(&place);
                    let named = |why| format!("{place}: {why}");
                    match self.planned(&place, wanted, &pass).await {
                        Ok(planned) => things.extend(planned.into_iter().map(|it| it.thing)),
                        Err(Error::Reject(why)) if wanted.is_some() => {
                            refused.get_or_insert(named(why));
                        }
                        Err(Error::Retry(why) | Error::Reject(why)) => {
                            unknown.get_or_insert(named(why));
                        }
                    }
                }
            }
        }
        let own = match (refused, unknown) {
            (Some(why), _) => Some(self.own(pass.serial, |change| Stage::Refused(change, why))),
            (None, Some(why)) => Some(self.own(pass.serial, |change| Stage::Failing(change, why))),
            (None, None) => None,
        };
        things.extend(own);
        things
    }

    /// Makes what `declared` wants, and looks again every [`LOOK`] and at each change of what it read, and
    /// sooner where a place could not be read or the database has not taken every event: neither keeps a
    /// host from repairing itself.
    async fn make(&mut self, declared: &Declared) -> Infallible {
        let mut pass = Pass::of::<M>(declared);
        let serial = pass.serial;
        self.say(serial, Stage::Making);
        pass.cause = Some(Cause::Own(self.journal.controller().clone()));
        let mut short = SHORTEST;
        loop {
            // The places left to make, or `None` for all of them.
            let mut left = None;
            let mut wait = SHORTEST;
            while let Err(failed) = self.pass(declared, &pass, &mut left).await {
                self.say(serial, |change| Stage::Failing(change, failed));
                if let Some(changed) = self.wait(wait).await {
                    pass.cause = Some(Cause::Event(changed));
                    left = None;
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
    /// changed: returns the place of the event that says so.
    async fn wait(&self, time: Duration) -> Option<Position> {
        let slept = pin!(self.journal.world().sleep(time));
        let replaced = pin!(self.journal.replaced());
        match select(select(slept, replaced), pin!(self.controller.changed())).await {
            Either::Left(_) => None,
            Either::Right((changed, _)) => Some(changed),
        }
    }

    /// Returns the first refusal for the declaration of `serial`, if there is one: of a place to be
    /// read, or of a change.
    fn refusal(&self, serial: u64) -> Option<String> {
        let unread = self.unread.iter().next();
        let unread = unread.map(|(place, why)| format!("{place}: {why}"));
        let mut things = self.journal.things();
        unread.or_else(|| {
            things.find_map(|(at, thing)| match &thing.stage {
                Stage::Refused(_, why) if thing.serial == serial => {
                    Some(format!("{}: {why}", at.name))
                }
                _ => None,
            })
        })
    }

    /// Records the controller's [own](Following::own) event.
    fn say(&mut self, serial: u64, stage: impl FnOnce(thing::Change) -> Stage) {
        let own = self.own(serial, stage);
        self.journal.record(own, None);
    }

    /// Returns the event of the controller itself, at the stage that `stage` returns for the
    /// declaration of `serial`.
    fn own(&self, serial: u64, stage: impl FnOnce(thing::Change) -> Stage) -> Thing {
        let change = thing::Change {
            from: None,
            to: Some(json!({ "declaration": serial }).to_string()),
            loses: None,
        };
        Thing {
            key: self.journal.controller().clone(),
            serial,
            found: None,
            outputs: BTreeMap::new(),
            whose: Whose::Ours,
            stage: stage(change),
        }
    }

    /// Returns each place that is `wanted`, and each that has a thing with an event.
    fn places(&self, wanted: &BTreeMap<String, M::Wanted>) -> BTreeSet<String> {
        let known = self.journal.things().map(|(at, _)| at.place.clone());
        wanted.keys().cloned().chain(known).collect()
    }

    /// Makes what `declared` wants in each place that is `left`, and leaves there those that failed.
    /// A place that refuses to be read is left as it is until the next look, which comes soon.
    ///
    /// # Errors
    ///
    /// Returns the first failure that may pass.
    async fn pass(
        &mut self,
        declared: &Declared,
        pass: &Pass,
        left: &mut Option<BTreeSet<String>>,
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
        let places = left.take().unwrap_or_else(|| self.places(&wanted));
        let mut failures = BTreeMap::new();
        for place in places {
            let made = match wanted.get(&place) {
                Some(wanted) => self.place(&place, Some(wanted), pass).await,
                None => self.undeclared(&place, pass).await,
            };
            match made {
                Ok(()) => {}
                Err(Error::Retry(why)) => drop(failures.insert(place, why)),
                Err(Error::Reject(why)) => drop(self.unread.insert(place, why)),
            }
        }
        let Some((place, why)) = failures.first_key_value() else {
            return Ok(());
        };
        let failure = format!("{place}: {why}");
        *left = Some(failures.into_keys().collect());
        Err(failure)
    }

    /// Deletes what the locket made in `place`, which the declaration no longer has, and forgets it.
    /// A place that refuses to be read is forgotten as it is.
    async fn undeclared(&mut self, place: &str, pass: &Pass) -> Result<()> {
        let refused = match self.place(place, None, pass).await {
            Err(Error::Reject(why)) => {
                eprintln!("`{place}` is no longer declared, and cannot be read: {why}");
                true
            }
            made => {
                made?;
                false
            }
        };
        let things = self.journal.at(place);
        let gone = things.filter(|(_, thing)| refused || thing.stage == Stage::Settled);
        let gone: Vec<Key> = gone.map(|(_, thing)| thing.key.clone()).collect();
        for key in gone {
            self.journal.remove(&key, None);
        }
        self.journal.sync(M::WAITS).await
    }

    /// Returns what is to be done about each thing in `place`: first each that is as `wanted`, then each
    /// change, in the order to make them. `wanted` is `None` for a place that the declaration no longer
    /// has, of which nothing is returned that is not the locket's.
    async fn planned(
        &self,
        place: &str,
        wanted: Option<&M::Wanted>,
        pass: &Pass,
    ) -> Result<Vec<Planned<M::Step>>> {
        let nothing = M::Wanted::default();
        let wants = wanted.unwrap_or(&nothing);
        let mut found = self.controller.find(place, wants).await?;
        let mut changes = plan::<M>(wants, &mut found, |name| {
            let newest = self.journal.newest(&self.journal.key(place, name));
            newest.is_some_and(|newest| newest.whose == Whose::Ours)
        });
        if pass.refuses {
            let refused = changes.into_iter().map(|change| change.refused(UNDEPLOYED));
            changes = refused.collect();
        }
        let changed: BTreeSet<String> = changes.iter().map(|change| change.thing.clone()).collect();
        let settled = found.iter().filter(|(name, found)| {
            !changed.contains(*name) && (wanted.is_some() || found.whose == Whose::Ours)
        });
        let settled = settled.map(|(name, _)| (name.clone(), None));
        let changes = changes.into_iter();
        let changes = changes.map(|change| (change.thing.clone(), Some(change)));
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
            let thing = Thing {
                key: self.journal.key(place, &name),
                serial: pass.serial,
                found: shown.as_ref().map(Value::to_string),
                outputs: there.map(|found| found.outputs.clone()).unwrap_or_default(),
                whose: there.map_or(Whose::Ours, |found| found.whose),
                stage,
            };
            Ok(Planned { name, thing, steps })
        });
        planned.collect()
    }

    /// Makes `wanted` in `place`, until a plan has nothing left to make but what is refused. Records each
    /// thing that is [planned](Following::planned), and the removal of each that is not there any more.
    ///
    /// # Errors
    ///
    /// Returns the first failure, once every other thing is made: [`Error::Retry`], or the refusal to
    /// read the place.
    async fn place(&mut self, place: &str, wanted: Option<&M::Wanted>, pass: &Pass) -> Result<()> {
        let cause = pass.cause.as_ref();
        let mut made: Vec<(String, thing::Change)> = Vec::new();
        // Each thing whose change was refused here, after steps that may have changed what is found.
        let mut refused = BTreeSet::new();
        loop {
            let planned = self.planned(place, wanted, pass).await?;
            let there: BTreeSet<&Key> = planned.iter().map(|planned| &planned.thing.key).collect();
            let gone = self.journal.at(place).map(|(_, thing)| &thing.key);
            let gone: Vec<Key> = gone.filter(|key| !there.contains(key)).cloned().collect();
            for key in gone {
                self.journal.remove(&key, cause);
            }
            let mut again = false;
            let mut failed = None;
            for Planned { name, thing, steps } in planned {
                let Stage::Making(change) = thing.stage.clone() else {
                    self.journal.record(thing, cause);
                    continue;
                };
                let at = |stage| Thing {
                    stage,
                    ..thing.clone()
                };
                let newest = self.journal.newest(&thing.key);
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
                    _ => self.journal.record(thing.clone(), cause),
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

    /// Makes `steps` in order, up to the first that fails.
    async fn steps(&self, place: &str, steps: &[M::Step]) -> Result<()> {
        for step in steps {
            self.controller.make(place, step, &Permit(())).await?;
        }
        Ok(())
    }
}

/// Returns `change` as its event writes it, of a thing whose state is `state`.
fn written<S>(change: &Change<S>, state: Option<&Value>) -> thing::Change {
    let from = state.map(|state| match &change.to {
        Some(to) => like(state, to),
        None => state.clone(),
    });
    thing::Change {
        from: from.map(|from| from.to_string()),
        to: change.to.as_ref().map(Value::to_string),
        loses: change.loses.clone(),
    }
}

/// Returns `state` as JSON.
fn state(state: &impl Serialize) -> Result<Value> {
    serde_json::to_value(state)
        .map_err(|error| Error::Reject(format!("a state does not serialize: {error}")))
}
