//! The loop that every maker runs: [`run`].

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{Either, select};
use futures::{Stream, StreamExt as _};
use locket::schema::database::Position;
use locket::schema::declaration::Declaration;
use locket::schema::setting::{HOST, REHEARSAL};
use locket::schema::thing::{self, At, Key, Stage, Thing, Whose};
use locket::schema::{Error, Name, Result};
use locket::{Declared, declarations, optional_setting, setting};
use serde::Serialize;
use serde_json::{Value, json};

use crate::journal::{Cause, Journal, Locket, World};
use crate::{Change, Found, Maker, Permit, Things, like, plan};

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

/// Why nothing [outside](Maker::OUTSIDE) a host changes from a declaration that is
/// [undeployed](Declaration::undeployed).
pub(crate) const UNDEPLOYED: &str = "it waits for the first `locket deploy`, which shows it";

/// Makes what the newest declaration says exists, with `maker`, for as long as the component runs: the
/// whole of its `wasi:cli/run`. A newer declaration ends what an older one began.
///
/// # Errors
///
/// Returns the error of a setting that the kernel sets, or of the kernel where it does not answer
/// which declaration is the newest.
///
/// # Panics
///
/// Never panics: the declarations never end.
pub async fn run<M: Maker>(maker: M) -> locket::Result<Infallible> {
    let host = setting(HOST)?;
    let rehearses = optional_setting(REHEARSAL)?.unwrap_or(false);
    follow(&maker, &Locket, declarations(), host, rehearses).await
}

/// Returns each thing that `maker` finds now in the places of the declaration whose encoding is `body`,
/// each as the encoding of its event: the whole of a component's `locket:maker/look`. Nothing is made
/// or published. `maker` is one of its own, so that the one that [runs](run) keeps what it has read.
///
/// # Errors
///
/// Returns [`Error::Reject`] for a body that does not decode, and the maker's error of a place, which
/// names it.
///
/// # Panics
///
/// Never panics: the declarations never end.
pub async fn look<M: Maker>(maker: M, body: Vec<u8>) -> Result<Vec<Vec<u8>>> {
    let declaration: Declaration = locket::schema::decode(&body)
        .map_err(|error| Error::Reject(format!("the declaration does not decode: {error}")))?;
    let newest = declarations().next().await.expect(ENDLESS)?;
    let mut declared = Declared::clone(&newest);
    declared.envelope.serial = declaration.serial;
    declared.declaration = Arc::new(declaration);
    let things = looked(&maker, &declared, &setting(HOST)?).await?;
    Ok(things.iter().map(locket::schema::encode).collect())
}

/// Returns each thing that `maker`, on `host`, finds in the places of `declared` ([`look`]).
pub(crate) async fn looked<M: Maker>(
    maker: &M,
    declared: &Declared,
    host: &Name,
) -> Result<Vec<Thing>> {
    let mut things = Vec::new();
    for (place, wanted) in maker.wanted(declared).await? {
        let found = maker.find(&place, &wanted).await.map_err(|error| {
            let named = |why| format!("{place}: {why}");
            match error {
                Error::Retry(why) => Error::Retry(named(why)),
                Error::Reject(why) => Error::Reject(named(why)),
            }
        })?;
        for (name, found) in found {
            things.push(Thing {
                key: Key {
                    host: host.clone(),
                    maker: M::NAME,
                    thing: Some(At {
                        place: place.clone(),
                        name,
                    }),
                },
                serial: declared.declaration.serial,
                found: Some(state(&found.state)?.to_string()),
                outputs: found.outputs,
                whose: found.whose,
                stage: Stage::Settled,
            });
        }
    }
    Ok(things)
}

/// Runs `maker` on `host` in `world`, for each of `declarations` ([`run`]).
pub(crate) async fn follow<M: Maker, W: World, E>(
    maker: &M,
    world: &W,
    mut declarations: impl Stream<Item = Result<Arc<Declared>, E>> + Unpin,
    host: Name,
    rehearses: bool,
) -> Result<Infallible, E> {
    let own = Key {
        host,
        maker: M::NAME,
        thing: None,
    };
    let mut following = Following {
        maker,
        journal: Journal::new(world, own),
        rehearses,
        unread: BTreeMap::new(),
    };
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

/// A maker as it follows the declarations.
struct Following<'a, M, W> {
    maker: &'a M,
    journal: Journal<'a, W>,
    /// Whether it finds what the log says, and makes nothing.
    rehearses: bool,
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

impl<M: Maker, W: World> Following<'_, M, W> {
    /// Makes what `declared` wants, and looks again every [`LOOK`] and at each change of what it read, and
    /// sooner where a place could not be read or the database has not taken every event: neither keeps a
    /// host from repairing itself.
    async fn make(&mut self, declared: &Declared) -> Infallible {
        let serial = declared.envelope.serial;
        self.own(serial, Stage::Making);
        let mut pass = Pass {
            serial,
            refuses: M::OUTSIDE && declared.declaration.undeployed(),
            cause: Some(Cause::Own(self.journal.maker().clone())),
        };
        let mut short = SHORTEST;
        loop {
            // The places left to make, or `None` for all of them.
            let mut left = None;
            let mut wait = SHORTEST;
            while let Err(failed) = self.pass(declared, &pass, &mut left).await {
                self.own(serial, |change| Stage::Failing(change, failed));
                if let Some(changed) = self.wait(wait).await {
                    pass.cause = Some(Cause::Event(changed));
                    left = None;
                    wait = SHORTEST;
                } else {
                    wait = LONGEST.min(wait * 2);
                }
            }
            let refused = self.refusal(serial);
            self.own(serial, |change| match refused {
                Some(why) => Stage::Refused(change, why),
                None => Stage::Settled,
            });
            self.journal.refresh();
            let synced = self.journal.sync(self.waits()).await;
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

    /// Waits `time`, until the database is another one, or until what the maker read has changed:
    /// returns the place of the event that says so.
    async fn wait(&self, time: Duration) -> Option<Position> {
        let slept = pin!(self.journal.world().sleep(time));
        let replaced = pin!(self.journal.replaced());
        match select(select(slept, replaced), pin!(self.maker.changed())).await {
            Either::Left(_) => None,
            Either::Right((changed, _)) => Some(changed),
        }
    }

    /// Returns whether nothing is made before the database answers.
    fn waits(&self) -> bool {
        M::WAITS || self.rehearses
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

    /// Records the maker itself, at the stage that `stage` returns for the declaration of `serial`.
    fn own(&mut self, serial: u64, stage: impl FnOnce(thing::Change) -> Stage) {
        let change = thing::Change {
            from: None,
            to: Some(json!({ "declaration": serial }).to_string()),
            replaces: false,
            loses: None,
        };
        let own = Thing {
            key: self.journal.maker().clone(),
            serial,
            found: None,
            outputs: BTreeMap::new(),
            whose: Whose::Ours,
            stage: stage(change),
        };
        self.journal.record(own, None);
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
        let synced = self.journal.sync(self.waits()).await;
        synced.map_err(|error| error.to_string())?;
        self.unread.clear();
        let mut wanted = match self.maker.wanted(declared).await {
            Ok(wanted) => wanted,
            Err(Error::Retry(why)) => return Err(why),
            Err(Error::Reject(why)) => {
                self.unread.insert(M::NAME.to_string(), why);
                return Ok(());
            }
        };
        let known = self.journal.things().map(|(at, _)| at.place.clone());
        let places = wanted.keys().cloned().chain(known).collect();
        let places = left.take().unwrap_or(places);
        let mut failures = BTreeMap::new();
        for place in places {
            let made = match wanted.remove(&place) {
                Some(wanted) => self.place(&place, &wanted, pass, true).await,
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
        let nothing = M::Wanted::default();
        let refused = match self.place(place, &nothing, pass, false).await {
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
        self.journal.sync(self.waits()).await
    }

    /// Makes `wanted` in `place`, until a plan has nothing left to make but what is refused. Records
    /// each thing found there, or where the place is not `declared`, each that is the locket's.
    ///
    /// # Errors
    ///
    /// Returns the first failure, once every other thing is made: [`Error::Retry`], or the refusal to
    /// read the place.
    async fn place(
        &mut self,
        place: &str,
        wanted: &M::Wanted,
        pass: &Pass,
        declared: bool,
    ) -> Result<()> {
        let cause = pass.cause.as_ref();
        let mut made: Vec<(String, thing::Change)> = Vec::new();
        // Each thing whose change was refused here, after steps that may have changed what is found.
        let mut refused = BTreeSet::new();
        loop {
            let mut found = if self.rehearses {
                self.remembered(place)?
            } else {
                self.maker.find(place, wanted).await?
            };
            let mut changes = plan::<M>(wanted, &mut found, |name| {
                let newest = self.journal.newest(&self.journal.key(place, name));
                newest.is_some_and(|newest| newest.whose == Whose::Ours)
            });
            if pass.refuses {
                let refused = changes.into_iter().map(|change| change.refused(UNDEPLOYED));
                changes = refused.collect();
            }
            self.settle(place, &found, &changes, pass, declared);
            let mut again = false;
            let mut failed = None;
            for change in changes {
                let key = self.journal.key(place, &change.thing);
                let found = found.get(&change.thing);
                let shown = found.map(|found| state(&found.state)).transpose()?;
                let written = written(&change, shown.as_ref());
                let thing = |stage| Thing {
                    key: key.clone(),
                    serial: pass.serial,
                    found: shown.as_ref().map(Value::to_string),
                    outputs: found.map(|found| found.outputs.clone()).unwrap_or_default(),
                    whose: found.map_or(Whose::Ours, |found| found.whose),
                    stage,
                };
                let newest = self.journal.newest(&key);
                let newest = newest.filter(|newest| newest.serial == pass.serial);
                let before = newest.and_then(|newest| match &newest.stage {
                    Stage::Refused(before, why)
                        if *before == written
                            || before.to == written.to && refused.contains(&change.thing) =>
                    {
                        Some(why.clone())
                    }
                    _ => None,
                });
                let failing = newest.is_some_and(|newest| {
                    matches!(&newest.stage, Stage::Failing(failing, _) if *failing == written)
                });
                let steps = match change.steps {
                    Err(why) => Err(why),
                    Ok(steps) => before.map_or(Ok(steps), Err),
                };
                let steps = match steps {
                    Ok(steps) => steps,
                    Err(why) => {
                        self.journal
                            .record(thing(Stage::Refused(written, why)), cause);
                        continue;
                    }
                };
                if self.rehearses {
                    let to = written.to.clone();
                    self.journal.record(thing(Stage::Making(written)), cause);
                    match to {
                        None => self.journal.remove(&key, None),
                        to => self.journal.record(
                            Thing {
                                found: to,
                                ..thing(Stage::Settled)
                            },
                            None,
                        ),
                    }
                    continue;
                }
                if made
                    .iter()
                    .any(|(name, made)| *name == change.thing && *made == written)
                {
                    failed.get_or_insert(format!("{}: {UNCHANGED}", change.thing));
                    let failing = Stage::Failing(written, UNCHANGED.to_owned());
                    self.journal.record(thing(failing), cause);
                    continue;
                }
                if !failing {
                    let making = thing(Stage::Making(written.clone()));
                    self.journal.record(making, cause);
                }
                self.journal.sync(self.waits()).await?;
                match self.steps(place, &steps).await {
                    Ok(()) => {
                        made.push((change.thing, written));
                        again = true;
                    }
                    Err(Error::Retry(why)) => {
                        failed.get_or_insert(format!("{}: {why}", change.thing));
                        self.journal
                            .record(thing(Stage::Failing(written, why)), None);
                    }
                    Err(Error::Reject(why)) => {
                        self.journal
                            .record(thing(Stage::Refused(written, why)), None);
                        refused.insert(change.thing);
                        again = true;
                    }
                }
            }
            self.journal.sync(self.waits()).await?;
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
            self.maker.make(place, step, &Permit(())).await?;
        }
        Ok(())
    }

    /// Records each thing `found` in `place` that no change is planned for, and the removal of each
    /// that is gone.
    fn settle(
        &mut self,
        place: &str,
        found: &Things<M::State>,
        changes: &[Change<M::Step>],
        pass: &Pass,
        declared: bool,
    ) {
        let planned: BTreeSet<&str> = changes.iter().map(|change| change.thing.as_str()).collect();
        let settled = |name: &str| !planned.contains(name);
        let shown = |found: &Found<M::State>| declared || found.whose == Whose::Ours;
        for (name, found) in found
            .iter()
            .filter(|(name, found)| settled(name) && shown(found))
        {
            let Ok(found_state) = state(&found.state) else {
                continue;
            };
            let thing = Thing {
                key: self.journal.key(place, name),
                serial: pass.serial,
                found: Some(found_state.to_string()),
                outputs: found.outputs.clone(),
                whose: found.whose,
                stage: Stage::Settled,
            };
            self.journal.record(thing, pass.cause.as_ref());
        }
        let gone = self
            .journal
            .at(place)
            .filter(|(name, _)| settled(name) && !found.get(*name).is_some_and(shown));
        let gone: Vec<Key> = gone.map(|(_, thing)| thing.key.clone()).collect();
        for key in gone {
            self.journal.remove(&key, pass.cause.as_ref());
        }
    }

    /// Returns what the log says was last found in `place`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] for a state that is not the maker's.
    fn remembered(&self, place: &str) -> Result<Things<M::State>> {
        let things = self.journal.at(place).filter_map(|(name, thing)| {
            let state = thing.found.as_ref()?;
            let state = serde_json::from_str(state).map_err(|error| {
                Error::Reject(format!(
                    "the log's state of `{name}` does not parse: {error}"
                ))
            });
            let (outputs, whose) = (thing.outputs.clone(), thing.whose);
            let found = state.map(|state| Found {
                state,
                outputs,
                whose,
            });
            Some(found.map(|found| (name.to_owned(), found)))
        });
        things.collect()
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
        replaces: change.replaces,
        loses: change.loses.clone(),
    }
}

/// Returns `state` as JSON.
fn state(state: &impl Serialize) -> Result<Value> {
    serde_json::to_value(state)
        .map_err(|error| Error::Reject(format!("a state does not serialize: {error}")))
}
