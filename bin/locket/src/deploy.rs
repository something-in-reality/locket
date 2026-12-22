//! `locket diff` and `locket deploy`.
//!
//! Both plan the same way ([`Plan::read`]) and print the same [`Plan`]: how the declaration of the
//! locket's files differs from the one that this machine runs, and what the hosts do about it in the
//! simulation. Where the person agrees, `deploy` hands the declaration to this machine's `locketd`,
//! which signs it as theirs and passes it on. Every host then moves to it on its own, with or without
//! this command, which only [follows](follow) their events until each runs it, or says why not.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;
use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use backon::BackoffBuilder as _;
use futures::StreamExt as _;
use futures::stream;
use identity::{Root, Seed};
use kernel::Message;
use schema::database::Start;
use schema::declaration::{Declaration, Envelope, Signed};
use schema::kernel::{Deploy, State, Status};
use schema::nix::{Add, BUILDER};
use schema::thing::{self, Stage, Thing};
use schema::{Error, Event as _, Name};
use tokio::time::Instant;

use crate::change::{Evaluated, changes};
use crate::line::{Line, Mark, elapsed};
use crate::locketd::{Locketd, WAITS};
use crate::rehearsal::{self, Observed};
use crate::story::{Event, Events, Says, Story, described, subject};
use crate::{Exit, Machine, Refusal, key};

/// How long the command waits for what may not come: the database's answer before a deploy, and the
/// builder's copy of the derivations.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long the database may be silent before the person is told so.
pub(crate) const SILENT: Duration = Duration::from_secs(10);

/// How long a deploy follows the hosts while it gets no further. This is twice the ten minutes that a
/// switch waits for its confirmation, so that one that reverts, through a second boot if it rebooted,
/// is told as such.
const QUIET: Duration = Duration::from_secs(1200);

/// How long a host that makes one thing is waited for while it is heard from, as for a build.
const LONG: Duration = Duration::from_secs(3600);

/// Prints what a deploy of the files that `within` finds would do.
///
/// # Errors
///
/// Returns the errors of [`Plan::read`], and the simulation's where the change does not run in it.
pub(crate) async fn diff(machine: &Machine, within: Option<&Path>) -> Result<Exit> {
    let plan = Plan::read(machine, within).await?;
    write!(machine.terminal.out(), "{plan}")?;
    let ran = plan.ran.as_ref();
    ran.map_err(|error| anyhow!("{error:#}"))?;
    Ok(if plan.refused() {
        Exit::Failed
    } else {
        Exit::Converged
    })
}

/// Prints what a deploy of the files that `within` finds does, asks unless `yes`, and deploys them:
/// hands the declaration to this machine's `locketd`, and follows the hosts until each runs it.
///
/// # Errors
///
/// Returns the errors of [`Plan::read`], and of asking; [`Refusal::Keyless`] where only the locket's
/// key makes what is new; and that of this machine's `locketd` where it refuses the declaration, as it
/// does one that was made from an older one than it runs.
pub(crate) async fn deploy(machine: &Machine, within: Option<&Path>, yes: bool) -> Result<Exit> {
    let started = Instant::now();
    let plan = Plan::read(machine, within).await?;
    let mut out = machine.terminal.out();
    write!(out, "{plan}")?;
    let locketd = machine.locketd();
    // Whether the builder has what it builds.
    let mut given = false;
    let envelope = if plan.moves() {
        let declaration = plan.declaration.as_ref();
        let declaration = declaration.map_err(|what| Refusal::Keyless(what.clone()))?;
        if !yes {
            ask(machine).await?;
        }
        let copying = copied(machine, declaration);
        if let Ok(copied) = tokio::time::timeout(PATIENCE, copying).await {
            copied.context("failed to give the builder what it builds")?;
            given = true;
        }
        hand(&locketd, &plan.before.envelope, declaration).await?
    } else {
        plan.before.envelope.clone()
    };
    let declaration = match &plan.declaration {
        Ok(declaration) if plan.moves() => declaration,
        _ => &plan.running,
    };
    // The builder that did not answer in time has it once it does.
    let mut copying = pin!(copied(machine, declaration));
    let exit = {
        let mut following = pin!(follow(&locketd, &envelope, declaration, &mut out));
        loop {
            tokio::select! {
                exit = &mut following => break exit?,
                copied = &mut copying, if !given => {
                    copied?;
                    given = true;
                }
            }
        }
    };
    if exit == Exit::Unfinished && !given {
        let builder = &declaration.builder.host;
        let text = format!(
            "{builder} never got what it has to build; run `locket deploy` again once it answers"
        );
        writeln!(out, "{}", Line::warning(text))?;
    }
    let serial = envelope.serial;
    if exit == Exit::Converged {
        let text = format!("deploy {serial} in {}", elapsed(started.elapsed()));
        writeln!(out, "{}", Line::status("Finished", text))?;
    }
    Ok(exit)
}

/// Asks the person at `machine`'s terminal whether to deploy.
///
/// # Errors
///
/// Returns [`Refusal::Unasked`] if there is no terminal to ask at, and [`Refusal::Cancelled`] unless
/// the person agrees.
async fn ask(machine: &Machine) -> Result<()> {
    let answer = machine
        .line("deploy these changes? [y/N] ".to_owned(), true)
        .await?;
    let answer = answer.ok_or(Refusal::Unasked)?;
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => Err(Refusal::Cancelled.into()),
    }
}

/// What a deploy of the files does. Its `Display` is what `diff` and `deploy` print.
#[derive(Debug)]
struct Plan {
    /// The declaration that this machine runs, which the new one is made from.
    before: Signed,
    /// That declaration.
    running: Declaration,
    /// The declaration that the files make, or what of it only the locket's key makes, which is not on
    /// this machine.
    declaration: Result<Declaration, String>,
    /// How the files' declaration differs from the running one.
    changes: Vec<Line>,
    /// What the hosts did about it in the simulation, or why the simulation did not run it.
    ran: Result<Vec<Event>>,
    /// Why the running declaration is deployed again where the files make no other.
    again: Option<String>,
    /// The hosts that do not run the running declaration yet, as far as the database says.
    behind: Vec<Name>,
    /// What the person ought to know: of the files, and of what the simulation could not know.
    notes: Vec<Line>,
}

impl Plan {
    /// Evaluates the files that `within` finds on `machine`, and runs the change from what the
    /// machine's `locketd` and the database say is.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Locketd`] if this machine runs no `locketd` that answers,
    /// [`Refusal::Undeclared`] if that has no declaration, the errors of [`Evaluated::read`], and
    /// [`Refusal::Manifest`] if the files make no declaration.
    async fn read(machine: &Machine, within: Option<&Path>) -> Result<Plan> {
        let evaluated = Evaluated::read(machine, within).await?;
        let locketd = machine.locketd();
        let mut declared = locketd.declared(None).await.map_err(Refusal::Locketd)?;
        let newer = declared.split_off(declared.len().min(1));
        if let Some(newer) = newer.first() {
            let by = by(&newer.envelope);
            return Err(anyhow!(
                "{by} deployed with a newer version of locket than this one"
            ));
        }
        let before = declared.pop().ok_or(Refusal::Undeclared)?;
        let running = before
            .read()
            .context("failed to read the running declaration")?;
        let stand = rehearsal::stand();
        let root = key::held(machine)?;
        let made = |root: Option<&Seed<Root>>| evaluated.declare(root, Some(&running));
        let (made, keyless) = match made(root.as_ref()) {
            // What only the key makes has a stand-in, so that the change can be shown without it.
            Err(manifest::Error::Keyless(what)) => (made(Some(&stand)), Some(what)),
            made => (made, None),
        };
        let (declaration, notes) = made.map_err(Refusal::Manifest)?;
        let changes = changes(&running, &declaration);
        let notes = notes.iter().map(|note| Line::warning(note.to_string()));
        let mut notes: Vec<Line> = notes.collect();
        let observed = Observed::read(&locketd, &running, &declaration, PATIENCE).await;
        notes.extend(observed.notes.iter().cloned());
        let again = match changes.is_empty() {
            true if running.undeployed() => Some("nobody has deployed these files yet".to_owned()),
            true => observed.again(&running).map(|why| {
                let serial = running.serial;
                format!("the files are those of deploy {serial}, but {why}")
            }),
            false => None,
        };
        let behind = observed.behind(&before.envelope, &running);
        let ran = if changes.is_empty() && again.is_none() {
            Ok(Vec::new())
        } else {
            let ran = rehearsal::run(machine, evaluated, &running, &declaration, observed).await;
            ran.map(|(events, more)| {
                notes.extend(more);
                events
            })
        };
        Ok(Plan {
            before,
            running,
            declaration: match keyless {
                Some(what) => Err(what),
                None => Ok(declaration),
            },
            changes,
            ran,
            again,
            behind,
            notes,
        })
    }

    /// Returns whether the deploy signs a declaration: the files make another than the running one, or
    /// that is deployed again.
    fn moves(&self) -> bool {
        !self.changes.is_empty() || self.again.is_some()
    }

    /// Returns the newest event of each thing that a maker changes or refuses to in the simulation, in
    /// the order of their names, which is the same at each run.
    fn made(&self) -> BTreeMap<&thing::Key, &Stage> {
        let events = self.ran.iter().flatten();
        let made = events.filter_map(|event| match &event.says {
            Says::Makes(Thing { key, stage, .. }) => {
                let made = key.thing.is_some() && stage.change().is_some();
                made.then_some((key, stage))
            }
            _ => None,
        });
        made.collect()
    }

    /// Returns whether a maker refuses a change in the simulation.
    fn refused(&self) -> bool {
        let made = self.made();
        made.values()
            .any(|stage| matches!(stage, Stage::Refused(..)))
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for line in &self.changes {
            writeln!(f, "{line}")?;
        }
        for (key, stage) in self.made() {
            writeln!(f, "{}", planned(key, stage))?;
        }
        if let Err(error) = &self.ran {
            let text = format!("the simulation did not run this change: {error:#}");
            writeln!(f, "{}", Line::warning(text))?;
        }
        for note in &self.notes {
            writeln!(f, "{note}")?;
        }
        let serial = self.running.serial;
        match &self.again {
            Some(why) => writeln!(f, "{}", Line::note(why.clone())),
            None if self.changes.is_empty() => {
                let mut text = format!("nothing changes since deploy {serial}");
                if !self.behind.is_empty() {
                    text = format!("{text}, which {} does not run yet", self.behind.join(", "));
                }
                writeln!(f, "{}", Line::note(text))
            }
            None => Ok(()),
        }
    }
}

/// Returns the line that shows what a maker does about the thing `key` at `stage`.
fn planned(key: &thing::Key, stage: &Stage) -> Line {
    match stage {
        Stage::Failing(_, why) | Stage::Refused(_, why) => {
            Line::error(format!("{}: {why}", subject(key)))
        }
        Stage::Settled => Line::change(Mark::Change, subject(key)),
        Stage::Making(change) => {
            let mark = match (&change.from, &change.to) {
                (None, _) => Mark::New,
                (Some(_), None) => Mark::Remove,
                (Some(_), Some(_)) => Mark::Change,
            };
            Line::change(mark, described(key, change))
        }
    }
}

/// Hands `declaration`, made from the one of the envelope `before`, to `locketd`, which signs it as
/// the user's and runs it. Returns its envelope, not signed.
///
/// # Errors
///
/// Returns why `locketd` refuses it.
pub(crate) async fn hand(
    locketd: &Locketd,
    before: &Envelope,
    declaration: &Declaration,
) -> Result<Envelope> {
    let Signed { envelope, body } = Signed::draft(declaration, Some(before));
    let request = Deploy {
        envelope: envelope.clone(),
        body,
    };
    let handed = locketd.call(None, request).await;
    handed
        .map_err(|error| anyhow!(error).context("this machine's `locketd` refused the deploy"))?;
    Ok(envelope)
}

/// Gives the builder of `declaration` each derivation that it names, whose nix copies what it lacks
/// from the store of `machine`. Asks again while the builder may answer later, and each copy goes on
/// from what the one before it added.
///
/// # Errors
///
/// Returns nix's error, and the builder's where it refuses.
async fn copied(machine: &Machine, declaration: &Declaration) -> Result<()> {
    let (locketd, nix) = (machine.locketd(), machine.nix());
    let derivations = declaration.builds();
    let derivations = derivations.map(|built| built.derivation.path.to_string());
    let derivations: BTreeSet<String> = derivations.collect();
    let copy = || async {
        // What the builder's nix asks for is in the answer to the call that carries this one's store.
        let (mut asks, asked) = futures::channel::mpsc::channel(1);
        let request = Message::<Add> {
            value: Add {
                derivations: derivations.iter().cloned().collect(),
            },
            streams: vec![nix.serve(asked.boxed())?],
        };
        let answer = locketd
            .ask(None, Some(&declaration.builder.host), request)
            .await?;
        let mut asking = stream::iter(answer.streams).flatten();
        while let Some(chunk) = asking.next().await {
            // The store may stop once it has answered, before the builder's nix has.
            drop(futures::SinkExt::send(&mut asks, Ok(chunk?)).await);
        }
        anyhow::Ok(())
    };
    let mut waits = WAITS.build();
    loop {
        match copy().await {
            Err(error) if passes(&error) => {
                tokio::time::sleep(waits.next().unwrap_or(PATIENCE)).await;
            }
            copied => return copied,
        }
    }
}

/// Returns whether `error` is one of a call that may pass later.
fn passes(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<Error>(), Some(Error::Retry(_)))
}

/// Writes to `out` what the hosts tell as they move to `declaration`, whose envelope is `envelope`,
/// until each runs it or cannot, another declaration takes its place, or it gets no further for
/// [`QUIET`].
///
/// # Errors
///
/// Returns the database's error if it refuses to be read, and that of `out`.
pub(crate) async fn follow(
    locketd: &Locketd,
    envelope: &Envelope,
    declaration: &Declaration,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let topics = [Status::TOPIC, Thing::TOPIC];
    let mut events = Events::new(locketd, &topics, Start::Newest);
    let mut following = Following {
        envelope,
        declaration,
        story: Story::default(),
        deployed: BTreeSet::new(),
        reached: BTreeMap::new(),
    };
    let mut overtaken = pin!(overtaken(locketd, envelope));
    let (mut advanced, mut noted) = (Instant::now(), false);
    loop {
        let told = tokio::select! {
            biased;
            newer = &mut overtaken => {
                let text = format!(
                    "deploy {} was overtaken by {}, of {}",
                    envelope.serial, newer.serial, by(&newer)
                );
                writeln!(out, "{}", Line::error(text))?;
                return Ok(Exit::Failed);
            }
            told = events.next() => told?,
            () = tokio::time::sleep_until(advanced + SILENT), if !noted => {
                noted = true;
                if following.story.statuses.is_empty() {
                    let database = &declaration.database;
                    let text = format!(
                        "the hosts go on without the database on {database}, which does not answer yet"
                    );
                    writeln!(out, "{}", Line::note(locketd.unanswered(text)))?;
                }
                continue;
            }
            () = tokio::time::sleep_until(advanced + QUIET) => {
                for (host, phase) in following.phases() {
                    if let Phase::Moves(why) | Phase::Failed(why) = phase {
                        writeln!(out, "{}", Line::warning(format!("{host} does not run it yet: {why}")))?;
                    }
                }
                let minutes = QUIET.as_secs() / 60;
                let text = format!("nothing got further for {minutes} minutes; the hosts go on");
                writeln!(out, "{}", Line::note(text))?;
                return Ok(Exit::Unfinished);
            }
        };
        for line in told.iter().flat_map(|event| following.tell(event)) {
            writeln!(out, "{line}")?;
        }
        if following.advances(&told) {
            advanced = Instant::now();
        }
        let (lines, exit) = following.moved();
        for line in lines {
            writeln!(out, "{line}")?;
        }
        out.flush()?;
        if let Some(exit) = exit {
            return Ok(exit);
        }
    }
}

/// Returns who deployed the declaration of `envelope`.
fn by(envelope: &Envelope) -> String {
    let signer = envelope.signer.as_ref();
    signer.map_or("the locket's key".to_owned(), ToString::to_string)
}

/// Returns the envelope that took the place of `envelope` on this machine, once one has.
async fn overtaken(locketd: &Locketd, envelope: &Envelope) -> Envelope {
    let mut waits = WAITS.build();
    loop {
        let declared = locketd.declared(Some(envelope.digest.clone())).await;
        let newest = declared.ok().and_then(|mut declared| declared.pop());
        match newest {
            Some(newest) if newest.envelope.digest != envelope.digest => return newest.envelope,
            _ => tokio::time::sleep(waits.next().unwrap_or(PATIENCE)).await,
        }
    }
}

/// How far a host is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    /// It runs the declaration, and has made what that says.
    Runs,
    /// It does not yet, for this reason.
    Moves(String),
    /// It cannot, for this reason.
    Failed(String),
}

/// The hosts as they move to a declaration.
struct Following<'a> {
    envelope: &'a Envelope,
    declaration: &'a Declaration,
    story: Story,
    /// The hosts that were told to run it.
    deployed: BTreeSet<Name>,
    /// What the hosts have done of it so far, and when the command heard so first.
    reached: BTreeMap<Reached, Instant>,
}

/// A step of a deploy that is done.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reached {
    /// The host runs the component as declared.
    Runs(Name, Name),
    /// The maker has begun with the thing, or with all of them.
    Begun(thing::Key),
    /// The maker has made the thing, or all of them.
    Made(thing::Key),
}

impl Following<'_> {
    /// Returns whether `events` say that a step of the deploy is done for the first time, or that a host that
    /// is at work is still there: a build may take an hour. What else a host says again every
    /// minute is no step, and neither is a failure, which may come back without end.
    fn advances(&mut self, events: &[Event]) -> bool {
        let mut advances = false;
        for event in events {
            match &event.says {
                Says::Runs(status) if self.makes(&status.host) => advances = true,
                Says::Runs(status) if status.digest.as_ref() == Some(&self.envelope.digest) => {
                    let running = status.components.iter();
                    let running = running.filter(|(_, state)| **state == State::Running);
                    for (component, _) in running {
                        let runs = Reached::Runs(status.host.clone(), component.clone());
                        advances |= self.reaches(runs);
                    }
                }
                Says::Makes(thing) if thing.serial >= self.envelope.serial => {
                    let key = thing.key.clone();
                    advances |= match &thing.stage {
                        Stage::Making(_) => self.reaches(Reached::Begun(key)),
                        Stage::Settled => self.reaches(Reached::Made(key)),
                        Stage::Failing(..) | Stage::Refused(..) => false,
                    };
                }
                _ => {}
            }
        }
        advances
    }

    /// Returns whether `step` is done for the first time.
    fn reaches(&mut self, step: Reached) -> bool {
        match self.reached.entry(step) {
            Entry::Vacant(entry) => {
                entry.insert(Instant::now());
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    /// Returns whether a maker on `host` is at work on a thing of the deploy, which it began less than
    /// [`LONG`] ago. What another host makes may wait for the builder, so it is at work once the
    /// builder is done.
    fn makes(&self, host: &Name) -> bool {
        let builder = &self.declaration.builder.host;
        let built = || self.stage(builder, &BUILDER) == Some(&Stage::Settled);
        let mut things = self.story.things.values();
        let makes = things.any(|thing| {
            let of_this = thing.serial >= self.envelope.serial && thing.key.thing.is_some();
            of_this
                && thing.key.host == *host
                && matches!(thing.stage, Stage::Making(_))
                && (self.reached.get(&Reached::Begun(thing.key.clone())))
                    .is_none_or(|begun| begun.elapsed() < LONG)
        });
        makes && (host == builder || built())
    }

    /// Folds in `event`, and returns what it tells of this deploy: nothing of an earlier one, and not
    /// that what a line told the beginning of is over.
    fn tell(&mut self, event: &Event) -> Vec<Line> {
        let current = match &event.says {
            Says::Runs(status) => status.digest.as_ref() == Some(&self.envelope.digest),
            Says::Makes(thing) => {
                thing.serial >= self.envelope.serial && thing.stage != Stage::Settled
            }
            _ => false,
        };
        let told = self.story.tell(event).into_iter();
        let told = told.filter(|told| current && !told.over);
        told.map(|told| told.line).collect()
    }

    /// Returns a line for each host that runs the declaration since the last call, and, once no host
    /// moves any more, why each that failed did, with how the deploy ended.
    fn moved(&mut self) -> (Vec<Line>, Option<Exit>) {
        let phases = self.phases();
        let mut lines = Vec::new();
        for (host, _) in phases.iter().filter(|(_, phase)| *phase == Phase::Runs) {
            if self.deployed.insert(host.clone()) {
                lines.push(Line::status("Deployed", host.to_string()));
            }
        }
        if phases
            .iter()
            .any(|(_, phase)| matches!(phase, Phase::Moves(_)))
        {
            return (lines, None);
        }
        let failed = phases.iter().filter_map(|(host, phase)| match phase {
            Phase::Failed(why) => Some(Line::error(format!("{host}: {why}"))),
            _ => None,
        });
        let runs = lines.len();
        lines.extend(failed);
        let exit = if lines.len() == runs {
            Exit::Converged
        } else {
            Exit::Failed
        };
        (lines, Some(exit))
    }

    /// Returns how far each host is.
    fn phases(&self) -> Vec<(Name, Phase)> {
        let hosts = self.declaration.hosts.keys();
        hosts.map(|host| (host.clone(), self.phase(host))).collect()
    }

    /// Returns what the maker `maker` on `host` does for the declaration.
    fn stage(&self, host: &Name, maker: &Name) -> Option<&Stage> {
        let key = thing::Key {
            host: host.clone(),
            maker: maker.clone(),
            thing: None,
        };
        let newest = self.story.things.get(&key);
        let newest = newest.filter(|newest| newest.serial >= self.envelope.serial);
        newest.map(|newest| &newest.stage)
    }

    /// Returns how far `host` is.
    fn phase(&self, host: &Name) -> Phase {
        let refused = |host| {
            let mut makers = self.declaration.makers(host);
            makers.find_map(|maker| match self.stage(host, maker)? {
                Stage::Refused(_, why) => Some(format!("{maker}: {why}")),
                _ => None,
            })
        };
        // A host whose kernel does not start under its new system says so through its maker alone.
        if let Some(why) = refused(host) {
            return Phase::Failed(why);
        }
        let Some(status) = self.story.statuses.get(host) else {
            // Its machine is a maker's to create, and does not come once that is refused.
            return if self
                .declaration
                .hosts
                .keys()
                .any(|host| refused(host).is_some())
            {
                Phase::Failed("it has never started".to_owned())
            } else {
                Phase::Moves("it has not said what it runs".to_owned())
            };
        };
        if status.digest.as_ref() != Some(&self.envelope.digest) {
            return Phase::Moves(match status.serial {
                Some(serial) => format!("it runs {serial}"),
                None => "it has no declaration".to_owned(),
            });
        }
        let components = self.declaration.components.iter();
        for (name, _) in components.filter(|(_, component)| component.runs_on(host)) {
            match status.components.get(name) {
                Some(State::Running) => {}
                Some(State::Restarting(ended) | State::Replacing(Some(ended))) => {
                    return Phase::Failed(format!("`{name}` does not start: {ended}"));
                }
                Some(State::Failed(why)) => return Phase::Failed(format!("`{name}`: {why}")),
                _ => return Phase::Moves(format!("`{name}` is loading")),
            }
        }
        for maker in self.declaration.makers(host) {
            match self.stage(host, maker) {
                Some(Stage::Settled) => {}
                Some(Stage::Failing(_, why)) => return Phase::Moves(format!("{maker}: {why}")),
                _ => return Phase::Moves(format!("{maker} is at work")),
            }
        }
        Phase::Runs
    }
}

#[cfg(test)]
mod tests {
    use schema::nix::NIXOS;
    use schema::test::{CLOUD, GUEST, declaration, status};
    use schema::thing::{At, Change, Key, Whose};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_deploy_gets_further_by_each_step_once_and_while_a_host_at_work_is_heard_from() {
        let declaration = declaration();
        let envelope = Signed::draft(&declaration, None).envelope;
        let mut following = Following {
            envelope: &envelope,
            declaration: &declaration,
            story: Story::default(),
            deployed: BTreeSet::new(),
            reached: BTreeMap::new(),
        };
        let mut advances = |host: Name, says: Says| {
            let event = Event {
                position: 1.into(),
                time: 0,
                cause: None,
                host: Some(host),
                says,
            };
            following.tell(&event);
            following.advances(&[event])
        };
        let runs = |host| Says::Runs(status(&declaration, &host));
        assert!(advances(CLOUD, runs(CLOUD)));
        assert!(advances(GUEST, runs(GUEST)));
        assert!(!advances(GUEST, runs(GUEST)));
        let makes = |host, maker, name: Option<&str>, stage| {
            let thing = name.map(|name| At {
                place: "store".to_owned(),
                name: name.to_owned(),
            });
            Says::Makes(Thing {
                key: Key { host, maker, thing },
                serial: envelope.serial,
                found: None,
                outputs: BTreeMap::new(),
                whose: Whose::Ours,
                stage,
            })
        };
        let making = || Stage::Making(Change::default());
        let builds = |stage| makes(GUEST, BUILDER, Some("system"), stage);
        let switches = || makes(CLOUD, NIXOS, Some("system"), making());
        assert!(advances(GUEST, builds(making())));
        assert!(advances(GUEST, runs(GUEST)));
        assert!(advances(CLOUD, switches()));
        assert!(!advances(CLOUD, runs(CLOUD)), "it waits for the builder");
        let failing = Stage::Failing(Change::default(), "no answer".to_owned());
        assert!(!advances(GUEST, builds(failing)));
        assert!(!advances(GUEST, runs(GUEST)));
        assert!(!advances(GUEST, builds(making())));
        assert!(advances(GUEST, builds(Stage::Settled)));
        assert!(advances(GUEST, makes(GUEST, BUILDER, None, Stage::Settled)));
        assert!(advances(CLOUD, runs(CLOUD)), "it has what it waited for");
        tokio::time::advance(LONG).await;
        assert!(!advances(CLOUD, runs(CLOUD)), "it is at it for too long");
    }
}
