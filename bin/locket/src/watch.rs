//! Displays what the hosts publish on the database. [`Phase`] is a host's progress toward the
//! declaration, computed from its kernel's status, its switch, its builder's builds and what its
//! makers have made. `status`
//! shows it once or on every change. A deploy's [`follow`] shows each change until every host
//! has finished. `logs` prints the lines a host's components wrote to standard error.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Result;
use database::Client;
use futures::StreamExt as _;
use jiff::{SignedDuration, Timestamp};
use schema::database::{Database as _, Followed, Item, Record, Start, Topic};
use schema::declaration::{Built, Declaration};
use schema::kernel::{Diagnostic, State, Status};
use schema::nix::{Build, BuildError, BuildStage, Stage, StorePath, Switch, SwitchError};
use schema::service::Failure;
use schema::thing::{self, Thing};
use schema::{Name, ParseError};
use tokio::time::Instant;

use crate::Refusal;
use crate::line::{Line, Mark};
use crate::operator::{Local, Within, reached};
use crate::{Exit, Machine, Operator, key};

/// How long a deploy follows the hosts while none of them changes state. This is twice the
/// ten minutes a switch waits for confirmation, so that a switch that reverts, through a second
/// boot if it rebooted, is reported as failed.
pub(crate) const QUIET: Duration = Duration::from_secs(1200);

/// A host's progress toward a declaration, computed from its switch, its builder's builds and
/// its kernel's status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The build of one of its store paths failed at the declaration's serial.
    Unbuilt {
        /// The store path.
        path: StorePath,
        /// The error.
        reason: BuildError,
    },
    /// Its switch to the declaration failed.
    Reverted(SwitchError),
    /// One of its store paths is being built.
    Building(StorePath),
    /// It is waiting to fetch its store paths.
    Fetching,
    /// Its switch is at the given stage.
    Switching(Stage),
    /// Its kernel has not published a status.
    Silent,
    /// Its kernel is at a different serial, or has no declaration.
    Applying(Option<u64>),
    /// A component it runs is not serving requests yet, with its state.
    Waiting {
        /// The component.
        component: Name,
        /// Its state.
        state: State,
    },
    /// A maker it runs has not made everything that the declaration says, with why it failed last, if
    /// it did.
    Making {
        /// The maker.
        maker: Name,
        /// Why it failed.
        failed: Option<String>,
    },
    /// Something that a maker it runs was to make is refused, for this reason.
    Refused {
        /// The maker.
        maker: Name,
        /// The reason.
        reason: String,
    },
    /// It runs the declaration.
    Runs,
}

impl Phase {
    /// Returns the phase of the host `name` of `declaration`, from its kernel's `status`, its
    /// newest `switch`, `builds`, the newest build of each derivation, and `makers`, the newest event
    /// of each maker by its name.
    #[must_use]
    pub(crate) fn of(
        declaration: &Declaration,
        name: &Name,
        status: Option<&Status>,
        switch: Option<&Switch>,
        builds: &BTreeMap<StorePath, Build>,
        makers: &BTreeMap<Name, Thing>,
    ) -> Phase {
        let serial = declaration.serial;
        let outputs: Vec<&Built> = declaration.holds(name).collect();
        let build = |built: &Built| {
            let build = builds.get(&built.derivation.path)?;
            (build.serial >= serial).then_some(build)
        };
        for built in &outputs {
            if let Some(Build {
                stage: BuildStage::Done(Err(reason)),
                ..
            }) = build(built)
            {
                return Phase::Unbuilt {
                    path: built.path.clone(),
                    reason: reason.clone(),
                };
            }
        }
        let switch = switch.filter(|switch| switch.serial >= serial);
        match switch.map(|switch| &switch.stage) {
            Some(Stage::Done(Err(reason))) => return Phase::Reverted(reason.clone()),
            Some(Stage::Done(Ok(()))) => {}
            Some(stage) => return Phase::Switching(stage.clone()),
            None if outputs.is_empty() => {}
            None => {
                let building = outputs.iter().find(|built| {
                    build(built).is_some_and(|build| build.stage == BuildStage::Building)
                });
                return match building {
                    Some(built) => Phase::Building(built.path.clone()),
                    None => Phase::Fetching,
                };
            }
        }
        let Some(status) = status else {
            return Phase::Silent;
        };
        if status.serial != Some(serial) {
            return Phase::Applying(status.serial);
        }
        let placed =
            (declaration.components.iter()).filter(|(_, component)| component.runs_on(name));
        for (component, _) in placed {
            match status.components.get(component) {
                Some(State::Running) => {}
                Some(state) => {
                    return Phase::Waiting {
                        component: component.clone(),
                        state: state.clone(),
                    };
                }
                None => {
                    return Phase::Waiting {
                        component: component.clone(),
                        state: State::Loading,
                    };
                }
            }
        }
        for maker in declaration.makers(name) {
            let newest = makers.get(maker).filter(|newest| newest.serial >= serial);
            let failed = match newest.map(|newest| &newest.stage) {
                Some(thing::Stage::Settled) => continue,
                Some(thing::Stage::Refused(_, reason)) => {
                    return Phase::Refused {
                        maker: maker.clone(),
                        reason: reason.clone(),
                    };
                }
                Some(thing::Stage::Failing(_, reason)) => Some(reason.clone()),
                Some(thing::Stage::Making(_)) | None => None,
            };
            let maker = maker.clone();
            return Phase::Making { maker, failed };
        }
        Phase::Runs
    }

    /// Returns whether the host is done, has failed, or is still pending.
    #[must_use]
    pub(crate) fn progress(&self) -> Progress {
        match self {
            Phase::Runs => Progress::Done,
            Phase::Unbuilt { .. }
            | Phase::Reverted(_)
            | Phase::Refused { .. }
            | Phase::Waiting {
                state: State::Restarting(_) | State::Failed(_),
                ..
            } => Progress::Failed,
            Phase::Silent
            | Phase::Building(_)
            | Phase::Fetching
            | Phase::Switching(_)
            | Phase::Applying(_)
            | Phase::Making { .. }
            | Phase::Waiting { .. } => Progress::Pending,
        }
    }

    /// Returns the line a deploy prints when `host` reaches this phase.
    #[must_use]
    pub(crate) fn line(&self, host: &Name) -> Line {
        match self {
            Phase::Unbuilt { path, reason } => {
                Line::error(format!("failed to build `{path}` for {host}: {reason}"))
            }
            Phase::Reverted(reason) => Line::error(format!("failed to switch {host}: {reason}")),
            Phase::Building(path) => Line::status("Building", format!("`{path}` for {host}")),
            Phase::Fetching => Line::status("Waiting", format!("for {host} to fetch store paths")),
            Phase::Switching(stage) => match stage {
                Stage::Fetching => Line::status("Fetching", format!("store paths on {host}")),
                Stage::Switching => Line::status("Switching", host.to_string()),
                Stage::Rebooting { .. } => Line::status("Rebooting", host.to_string()),
                Stage::Confirming => Line::status("Confirming", format!("switch of {host}")),
                Stage::Done(_) => Line::status("Switched", host.to_string()),
            },
            Phase::Silent => Line::status("Waiting", format!("for status from {host}")),
            Phase::Applying(Some(serial)) => {
                Line::status("Waiting", format!("for {host} (at serial {serial})"))
            }
            Phase::Applying(None) => {
                Line::status("Waiting", format!("for {host} (no declaration)"))
            }
            Phase::Waiting { component, state } => serving(host, component, state),
            Phase::Making {
                maker,
                failed: None,
            } => Line::status("Making", format!("`{maker}` on {host}")),
            Phase::Making {
                maker,
                failed: Some(reason),
            } => Line::warning(format!("`{maker}` on {host} tries again: {reason}")),
            Phase::Refused { maker, reason } => {
                Line::error(format!("`{maker}` on {host} was refused: {reason}"))
            }
            Phase::Runs => Line::status("Deployed", host.to_string()),
        }
    }
}

/// Returns the line for the component `component` on `host` in the state `state`.
fn serving(host: &Name, component: &Name, state: &State) -> Line {
    let on = format!("`{component}` on {host}");
    match state {
        State::Running => Line::status("Running", on),
        State::Loading => Line::status("Loading", on),
        State::Missing { file } => Line::status("Waiting", format!("for `{file}` ({on})")),
        State::Restarting(ended) => Line::error(format!("{on} is restarting: {ended}")),
        State::Replacing(Some(ended)) => Line::status("Replacing", format!("{on}: {ended}")),
        State::Replacing(None) => Line::status("Replacing", on),
        State::Failed(reason) => Line::error(format!("{on} failed: {reason}")),
    }
}

/// Whether a host is done, has failed, or is still moving to a declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    /// It runs the declaration.
    Done,
    /// It is still moving to the declaration.
    Pending,
    /// A build, its switch or a component failed.
    Failed,
}

/// Returns how following ends, given each host's progress: failed if any host failed, otherwise
/// converged. Returns `None` while any host is pending.
pub(crate) fn verdict(progress: impl IntoIterator<Item = Progress>) -> Option<Exit> {
    let progress: Vec<Progress> = progress.into_iter().collect();
    if progress.contains(&Progress::Pending) {
        return None;
    }
    Some(if progress.contains(&Progress::Failed) {
        Exit::Failed
    } else {
        Exit::Converged
    })
}

/// The last phase shown for each host while following a deploy, and the last line for each thing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Following {
    shown: BTreeMap<Name, Phase>,
    made: BTreeMap<thing::Key, Line>,
}

impl Following {
    /// Folds in `things`, the newest event of each thing, and returns the line of each that a maker
    /// began to change, failed to or was refused since, for the declaration of `serial`.
    pub(crate) fn things<'a>(
        &mut self,
        things: impl Iterator<Item = &'a Thing>,
        serial: u64,
    ) -> Vec<Line> {
        let lines = things
            .filter(|thing| thing.serial >= serial)
            .filter_map(|thing| {
                let line = made(thing)?;
                let shown = self.made.insert(thing.key.clone(), line.clone());
                (shown.as_ref() != Some(&line)).then_some(line)
            });
        lines.collect()
    }

    /// Folds in `phases`, read `quiet` after any host last changed. Returns a line for each
    /// host whose phase changed, and how following ends, or `None` while a host is pending.
    /// A host in `uncreated` counts as failed and gets no line. Following ends unfinished once
    /// [`QUIET`] passes with no host changing.
    pub(crate) fn fold(
        &mut self,
        phases: &BTreeMap<Name, Phase>,
        uncreated: &BTreeSet<Name>,
        quiet: Duration,
    ) -> (Vec<Line>, Option<Exit>) {
        let followed = phases.iter().filter(|(host, _)| !uncreated.contains(*host));
        let mut lines = Vec::new();
        for (host, phase) in followed.clone() {
            if self.shown.get(host) != Some(phase) {
                lines.push(phase.line(host));
                self.shown.insert(host.clone(), phase.clone());
            }
        }
        let progress = followed.map(|(_, phase)| phase.progress());
        let progress = progress.chain(uncreated.iter().map(|_| Progress::Failed));
        let exit = match verdict(progress) {
            None if lines.is_empty() && quiet >= QUIET => Some(Exit::Unfinished),
            exit => exit,
        };
        (lines, exit)
    }
}

/// Returns the line that shows what its maker does about `thing`: the change, or why it failed. `None`
/// for a maker itself, and for a thing that does not change.
pub(crate) fn made(thing: &Thing) -> Option<Line> {
    let at = thing.key.thing.as_ref()?;
    let subject = format!("{} {}: {}", thing.key.maker, at.place, at.name);
    let change = match &thing.stage {
        thing::Stage::Settled => return None,
        thing::Stage::Making(change) => change,
        thing::Stage::Failing(_, reason) => {
            return Some(Line::warning(format!("{subject} is tried again: {reason}")));
        }
        thing::Stage::Refused(_, reason) => {
            return Some(Line::error(format!("{subject} was refused: {reason}")));
        }
    };
    Some(match (&change.from, &change.to) {
        (Some(from), Some(to)) if change.replaces => {
            Line::change(Mark::Replace, format!("{subject} {from} -> {to}"))
        }
        (Some(from), Some(to)) => Line::change(Mark::Change, format!("{subject} {from} -> {to}")),
        (None, Some(to)) => Line::change(Mark::New, format!("{subject} {to}")),
        (_, None) => Line::change(Mark::Remove, subject),
    })
}

/// Tables of what the hosts publish in the database, kept up to date: each host's status and
/// newest switch, each derivation's newest build, and the newest event of each maker and of each
/// thing it makes.
#[derive(Debug)]
pub(crate) struct Tables {
    statuses: Followed<Status, Client>,
    switches: Followed<Switch, Client>,
    builds: Followed<Build, Client>,
    things: Followed<Thing, Client>,
}

impl Tables {
    /// Subscribes to the topics of `database` and folds each up to its first bookmark, which
    /// gives the tables at the topics' current state.
    pub(crate) async fn read(database: &Client) -> Result<Tables, database::Error> {
        let topics = (
            Topic::from(database.clone()),
            Topic::from(database.clone()),
            Topic::from(database.clone()),
            Topic::from(database.clone()),
        );
        let (statuses, switches, builds, things) = tokio::try_join!(
            topics.0.follow(),
            topics.1.follow(),
            topics.2.follow(),
            topics.3.follow()
        )?;
        Ok(Tables {
            statuses,
            switches,
            builds,
            things,
        })
    }

    /// Returns each host's newest status.
    pub(crate) fn statuses(&self) -> BTreeMap<Name, Status> {
        let statuses = self.statuses.table().iter();
        let statuses = statuses.filter_map(|(_, event)| {
            let status = event.value.clone()?;
            Some((status.host.clone(), status))
        });
        statuses.collect()
    }

    /// Returns each host's newest switch.
    pub(crate) fn switches(&self) -> BTreeMap<Name, Switch> {
        let switches = self.switches.table().iter();
        let switches = switches.filter_map(|(_, event)| {
            let switch = event.value.clone()?;
            Some((switch.host.clone(), switch))
        });
        switches.collect()
    }

    /// Returns each host of `declaration` with its phase and its status.
    fn phases(&self, declaration: &Declaration) -> BTreeMap<Name, (Phase, Option<Status>)> {
        let (statuses, switches) = (self.statuses.table(), self.switches.table());
        let builds: BTreeMap<StorePath, Build> = (self.builds.table().iter())
            .filter_map(|(_, event)| {
                let build = event.value.clone()?;
                Some((build.derivation.clone(), build))
            })
            .collect();
        let mut makers: BTreeMap<Name, BTreeMap<Name, Thing>> = BTreeMap::new();
        for thing in self.things().filter(|thing| thing.key.thing.is_none()) {
            let on = makers.entry(thing.key.host.clone()).or_default();
            on.insert(thing.key.maker.clone(), thing.clone());
        }
        let none = BTreeMap::new();
        (declaration.hosts.keys())
            .map(|host| {
                let status = statuses.get(host).and_then(|event| event.value.clone());
                let switch = switches.get(host).and_then(|event| event.value.clone());
                let makers = makers.get(host).unwrap_or(&none);
                let (status, switch) = (status.as_ref(), switch.as_ref());
                let phase = Phase::of(declaration, host, status, switch, &builds, makers);
                let status = status.cloned();
                (host.clone(), (phase, status))
            })
            .collect()
    }

    /// Returns the newest event of each maker and of each thing that one makes, in order.
    pub(crate) fn things(&self) -> impl Iterator<Item = &Thing> {
        let things = self.things.table().iter();
        things.filter_map(|(_, event)| event.value.as_ref())
    }

    /// Returns whether an attempt at `declaration`'s serial was rejected: a build of a store path
    /// that a host has, a host's switch, or what a maker makes.
    pub(crate) fn rejected(&self, declaration: &Declaration) -> bool {
        let phases = self.phases(declaration);
        phases.values().any(|(phase, _)| {
            matches!(
                phase,
                Phase::Unbuilt { .. } | Phase::Reverted(_) | Phase::Refused { .. }
            )
        })
    }

    /// Returns once a table is folded up to its subscription's next bookmark, or `false` if a
    /// subscription has ended. A table whose fold is interrupted keeps the items it has read.
    async fn changed(&mut self) -> bool {
        tokio::select! {
            biased;
            changed = self.statuses.changed() => changed.is_ok(),
            changed = self.switches.changed() => changed.is_ok(),
            changed = self.builds.changed() => changed.is_ok(),
            changed = self.things.changed() => changed.is_ok(),
        }
    }
}

/// Follows the hosts of `declaration` on the database of `local`, counting each host in
/// `uncreated` as failed. Writes each line [`Following::fold`] returns to `out`, until it returns
/// how following ends. If the tables cannot be read within [`QUIET`] after a host last changed,
/// following ends unfinished.
///
/// # Errors
///
/// Returns the error of `out`, and [`Refusal::Unreachable`] if the database rejects the read.
pub(crate) async fn follow(
    local: &Local,
    declaration: &Declaration,
    uncreated: &BTreeSet<Name>,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let mut following = Following::default();
    let mut moved = Instant::now();
    let database = local.database();
    loop {
        let read = tokio::time::timeout_at(moved + QUIET, Tables::read(&database));
        let Ok(tables) = read.await else {
            return Ok(Exit::Unfinished);
        };
        let mut tables = tables.map_err(Refusal::Unreachable)?;
        loop {
            let phases = tables.phases(declaration).into_iter();
            let phases: BTreeMap<Name, Phase> =
                phases.map(|(host, (phase, _))| (host, phase)).collect();
            let mut lines = following.things(tables.things(), declaration.serial);
            if !lines.is_empty() {
                moved = Instant::now();
            }
            let (shown, exit) = following.fold(&phases, uncreated, moved.elapsed());
            lines.extend(shown);
            if !lines.is_empty() {
                moved = Instant::now();
            }
            for line in lines {
                writeln!(out, "{line}")?;
            }
            if let Some(exit) = exit {
                return Ok(exit);
            }
            tokio::select! {
                biased;
                changed = tables.changed() => if !changed { break },
                () = tokio::time::sleep_until(moved + QUIET) => {}
            }
        }
    }
}

/// Options for how `status` shows what the hosts run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Shown {
    /// Adds a column with each host's system.
    pub(crate) long: bool,
    /// Shows the hosts again whenever the database changes, until interrupted.
    pub(crate) watch: bool,
}

/// Returns what `status` prints for `phases`: a table with a row per host with its version,
/// serial and running components, and its system if `long` is set; then the line a deploy
/// prints for each host that does not run the declaration, and for each component not running.
fn status_table(
    declaration: &Declaration,
    phases: &BTreeMap<Name, (Phase, Option<Status>)>,
    long: bool,
) -> String {
    let mut header = vec!["HOST", "VERSION", "SERIAL", "RUNNING"];
    if long {
        header.push("SYSTEM");
    }
    let mut hosts = vec![header.into_iter().map(str::to_owned).collect::<Vec<_>>()];
    let mut lines = Vec::new();
    for (name, (phase, status)) in phases {
        let (version, serial, running) = match status {
            Some(status) => {
                let running = (status.components.values())
                    .filter(|state| **state == State::Running)
                    .count();
                (
                    status.version.to_string(),
                    status
                        .serial
                        .map_or("-".to_owned(), |serial| serial.to_string()),
                    format!("{running}/{}", status.components.len()),
                )
            }
            None => ("-".to_owned(), "-".to_owned(), "-".to_owned()),
        };
        let mut row = vec![name.to_string(), version, serial, running];
        if long {
            let system = (declaration.hosts.get(name)).and_then(|host| host.system.as_ref());
            row.push(system.map_or("-".to_owned(), |system| system.path.to_string()));
        }
        hosts.push(row);
        let stopped = (status.iter().flat_map(|status| &status.components))
            .filter(|(_, state)| **state != State::Running);
        if !matches!(phase, Phase::Runs | Phase::Waiting { .. }) {
            lines.push(phase.line(name));
        }
        lines.extend(stopped.map(|(component, state)| serving(name, component, state)));
    }
    let mut text = table(&hosts);
    text.extend(lines.iter().map(|line| format!("{line}\n")));
    text
}

/// How long after a unit failed `status` shows it.
const RECENT: SignedDuration = SignedDuration::from_hours(24);

/// Returns the line `status` prints for `event`, the newest failure of a unit, unless it is older
/// than [`RECENT`] at `now`. It has the unit, when and why it failed, how often if more than once,
/// and the last line the unit wrote.
fn failure_line(event: &Record<Failure>, now: Timestamp) -> Option<String> {
    let failure = event.value.as_ref()?;
    let time = Timestamp::from_millisecond(i64::try_from(event.time).ok()?).ok()?;
    if now.duration_since(time) > RECENT {
        return None;
    }
    let Failure {
        host,
        unit,
        result,
        times,
        lines,
        ..
    } = failure;
    let often = match times {
        0 | 1 => String::new(),
        times => format!(", {times} times"),
    };
    let why = (lines.lines().next_back()).map_or(String::new(), |line| format!(": {line}"));
    Some(format!(
        "{host}: {unit} failed at {time:.0} ({result}{often}){why}"
    ))
}

/// Returns `rows` as lines of columns separated by two spaces, each column as wide as its widest
/// cell, with no padding after the last.
fn table(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or_default();
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            let cells = rows.iter().filter_map(|row| row.get(column));
            cells
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or_default()
        })
        .collect();
    let mut text = String::new();
    for row in rows {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(&widths) {
            line.push_str(&format!("{cell:<width$}  "));
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

/// Writes to `out` what each host of the running declaration runs, with its phase, for the
/// locket `locket` that `within` finds from `machine`. With [`Shown::watch`], writes it again
/// on every change. Exits converged if every host runs the declaration, failed if one failed,
/// and unfinished otherwise.
///
/// # Errors
///
/// Returns [`Refusal::Undeclared`] if no declaration has been published,
/// [`Refusal::Unreachable`] if the database does not respond, and the errors of the key, of
/// reaching the locket, of the kernel and of `out`.
pub(crate) async fn status(
    machine: &Machine,
    within: &Within,
    locket: Option<&Name>,
    shown: Shown,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let root = key::read(machine)?;
    let address = within.address(machine, locket).await?;
    let operator = Operator::new(&root, address, machine);
    let (local, declaration) = published(&operator).await?;
    let mut tables = reached(Tables::read(&local.database()))
        .await
        .map_err(Refusal::Unreachable)?;
    // A locket whose declaration is older than the topic has no failures to show.
    let failures = Topic::<Failure, _>::from(local.database());
    let mut failures = failures.follow().await.ok();
    let mut last = None;
    loop {
        let phases = tables.phases(&declaration);
        let mut table = status_table(&declaration, &phases, shown.long);
        let now = Timestamp::try_from(local.kernel.now()).unwrap_or(Timestamp::UNIX_EPOCH);
        let newest = failures.iter().flat_map(|failures| failures.table().iter());
        for line in newest.filter_map(|(_, event)| failure_line(event, now)) {
            table.push_str(&format!("{line}\n"));
        }
        if last.as_ref() != Some(&table) {
            if last.is_some() {
                writeln!(out)?;
            }
            write!(out, "{table}")?;
            last = Some(table);
        }
        if !shown.watch {
            let progress = phases.values().map(|(phase, _)| phase.progress());
            return Ok(verdict(progress).unwrap_or(Exit::Unfinished));
        }
        let failed = async {
            match &mut failures {
                Some(failures) => failures.changed().await.is_ok(),
                None => std::future::pending().await,
            }
        };
        let current = tokio::select! {
            biased;
            current = tables.changed() => current,
            current = failed => current,
        };
        if !current {
            tables = reached(Tables::read(&local.database()))
                .await
                .map_err(Refusal::Unreachable)?;
            failures = Topic::from(local.database()).follow().await.ok();
        }
    }
}

/// Starts the operator's kernel with no components, and returns it with the running declaration.
///
/// # Errors
///
/// Returns [`Refusal::Undeclared`] if no declaration has been published, and the errors of the
/// kernel and of reading the declaration.
async fn published(operator: &Operator<'_>) -> Result<(Local, Declaration)> {
    let local = operator.kernel(BTreeMap::new()).await?;
    let (running, _) = operator.running(&local).await?;
    let running = running.ok_or(Refusal::Undeclared)?;
    Ok((local, running.declaration))
}

/// A time given to `--since` or `--until`: a timestamp, or a span before now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// An RFC 3339 timestamp.
    At(Timestamp),
    /// A span before now, such as `1h` or `30m`.
    Ago(SignedDuration),
}

impl Moment {
    /// Returns the time this moment refers to, given the current time `now`.
    fn at(self, now: Timestamp) -> Timestamp {
        match self {
            Moment::At(time) => time,
            Moment::Ago(span) => now.saturating_sub(span).unwrap_or(Timestamp::MIN),
        }
    }
}

impl FromStr for Moment {
    type Err = ParseError;

    /// Parses an RFC 3339 timestamp, or a positive span before now in hours, minutes and seconds.
    fn from_str(text: &str) -> Result<Moment, ParseError> {
        if let Ok(time) = text.parse() {
            return Ok(Moment::At(time));
        }
        match text.parse::<SignedDuration>() {
            Ok(span) if span.is_positive() => Ok(Moment::Ago(span)),
            _ => Err(ParseError::new(
                "time: an RFC 3339 timestamp or a span such as `1h`",
                text,
            )),
        }
    }
}

/// The lines `logs` prints: a host's lines, from one component or every component, between two
/// times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    /// The host.
    pub(crate) host: Name,
    /// The component; every component if `None`.
    pub(crate) component: Option<Name>,
    /// The earliest line's time.
    pub(crate) since: Option<Moment>,
    /// The latest line's time.
    pub(crate) until: Option<Moment>,
    /// Whether to keep printing lines as the database appends them, until interrupted.
    pub(crate) follow: bool,
}

impl Query {
    /// Returns whether the query selects the line `diagnostic`, published by the kernel of
    /// `host` and appended to the database at `time`, given the current time `now`.
    fn selects(
        &self,
        host: &Name,
        diagnostic: &Diagnostic,
        time: Timestamp,
        now: Timestamp,
    ) -> bool {
        *host == self.host
            && (self.component.as_ref()).is_none_or(|component| *component == diagnostic.component)
            && self.since.is_none_or(|since| time >= since.at(now))
            && self.until.is_none_or(|until| time <= until.at(now))
    }
}

/// Returns the line for `event` of `locket.diagnostic.v3` if `query` selects it, given the current
/// time `now`. The line contains its time to the second, its component, the count of the
/// component's lines dropped before it (if any), and the text. The event's host is its author's.
fn line(query: &Query, event: &Record, now: Timestamp) -> Option<String> {
    let host = event.author.placement()?.site.host()?;
    let diagnostic = schema::decode::<Diagnostic>(event.value.as_deref()?).ok()?;
    let millisecond = i64::try_from(event.time).ok()?;
    let time = Timestamp::from_millisecond(millisecond).ok()?;
    let Diagnostic {
        component,
        line,
        lost,
        ..
    } = &diagnostic;
    let selected = query.selects(host, &diagnostic, time, now);
    selected.then(|| match lost {
        0 => format!("{time:.0} {component}: {line}"),
        lost => format!("{time:.0} {component}: ({lost} lines dropped) {line}"),
    })
}

/// Writes to `out` each line selected by `query` from the database of the locket `locket` that
/// `within` finds from `machine`. With [`Query::follow`], then writes each new line as the database
/// appends it, until interrupted.
///
/// # Errors
///
/// As [`status`].
pub(crate) async fn logs(
    machine: &Machine,
    within: &Within,
    locket: Option<&Name>,
    query: &Query,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    use schema::Event as _;
    let root = key::read(machine)?;
    let address = within.address(machine, locket).await?;
    let operator = Operator::new(&root, address, machine);
    let (local, _) = published(&operator).await?;
    let database = local.database();
    let now = || Timestamp::try_from(local.kernel.now()).unwrap_or(Timestamp::UNIX_EPOCH);
    let (started, mut live) = (now(), false);
    let events = database
        .subscribe(&Diagnostic::TOPIC, None, Start::All)
        .await;
    let mut events = events.map_err(Refusal::Unreachable)?;
    while let Some(item) = events.next().await {
        match item.map_err(Refusal::Unreachable)? {
            Item::Event(event) => {
                let now = if live { now() } else { started };
                if let Some(line) = line(query, &event, now) {
                    writeln!(out, "{line}")?;
                }
            }
            Item::Bookmark(_) if !query.follow => break,
            Item::Bookmark(_) => live = true,
        }
    }
    Ok(Exit::Converged)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use jiff::{SignedDuration, Timestamp};
    use schema::ParseError;
    use schema::kernel::{Diagnostic, State, Status};
    use schema::nix::{Build, BuildError, BuildStage, Stage, Switch, SwitchError};
    use schema::test::{CLOUD, GUEST, SITE};

    use super::{Following, Moment, Phase, QUIET, Query, verdict};
    use crate::Exit;
    use crate::line::Line;

    #[test]
    fn a_failed_host_makes_the_verdict_failed() {
        let failed = Phase::Reverted(SwitchError::Unconfirmed);
        let progress = |phases: &[Phase]| phases.iter().map(Phase::progress).collect::<Vec<_>>();
        let verdicts = [
            verdict(progress(&[Phase::Runs, failed.clone()])),
            verdict(progress(&[Phase::Runs, Phase::Runs])),
            verdict(progress(&[failed, Phase::Fetching])),
        ];
        assert_eq!(verdicts, [Some(Exit::Failed), Some(Exit::Converged), None]);
    }

    #[test]
    fn nothing_moving_for_the_quiet_period_is_unfinished() {
        let phases = BTreeMap::from([(CLOUD, Phase::Fetching), (GUEST, Phase::Runs)]);
        let mut following = Following::default();
        let none = BTreeSet::new();
        let shown = following.fold(&phases, &none, Duration::ZERO);
        let lines = vec![
            Line::status("Waiting", "for cloud to fetch store paths"),
            Line::status("Deployed", "guest"),
        ];
        assert_eq!(shown, (lines, None));
        let before = following.fold(&phases, &none, QUIET - Duration::from_secs(1));
        assert_eq!(before, (Vec::new(), None));
        let quiet = following.fold(&phases, &none, QUIET);
        assert_eq!(quiet, (Vec::new(), Some(Exit::Unfinished)));
    }

    #[test]
    fn a_host_that_moves_begins_the_quiet_period_again() {
        let mut phases = BTreeMap::from([(CLOUD, Phase::Fetching), (GUEST, Phase::Runs)]);
        let mut following = Following::default();
        let none = BTreeSet::new();
        following.fold(&phases, &none, Duration::ZERO);
        phases.insert(CLOUD, Phase::Switching(Stage::Switching));
        let moved = following.fold(&phases, &none, QUIET);
        let line = Line::status("Switching", "cloud");
        assert_eq!(moved, (vec![line], None));
    }

    #[test]
    fn a_host_whose_machine_was_not_created_is_failed() {
        let phases = BTreeMap::from([(CLOUD, Phase::Silent), (GUEST, Phase::Runs)]);
        let mut following = Following::default();
        let folded = following.fold(&phases, &BTreeSet::from([CLOUD]), Duration::ZERO);
        let line = Line::status("Deployed", "guest");
        assert_eq!(folded, (vec![line], Some(Exit::Failed)));
    }

    #[test]
    fn a_hosts_phase_reads_its_switch_then_builds_then_status() {
        let declaration = schema::test::declaration();
        let system = declaration.hosts[&GUEST].system.clone().expect("a system");
        let derivation = system.derivation.path.clone();
        let switch = |stage| Switch {
            host: GUEST,
            serial: 1,
            system: Some(system.path.clone()),
            stage,
        };
        let build = |stage| {
            let derivation = derivation.clone();
            BTreeMap::from([(
                derivation.clone(),
                Build {
                    derivation,
                    serial: 1,
                    stage,
                },
            )])
        };
        let status = schema::test::status(&declaration, &GUEST);
        let applying = Status {
            serial: None,
            ..status.clone()
        };
        let loading = Status {
            components: status
                .components
                .keys()
                .map(|c| (c.clone(), State::Loading))
                .collect(),
            ..status.clone()
        };
        let first = status
            .components
            .keys()
            .next()
            .expect("a component")
            .clone();
        let failed = BuildError::Rejected("refused".into());
        let (done, none) = (switch(Stage::Done(Ok(()))), BTreeMap::new());
        let of = |status: Option<&Status>, switch: Option<&Switch>, builds: &BTreeMap<_, _>| {
            Phase::of(
                &declaration,
                &GUEST,
                status,
                switch,
                builds,
                &BTreeMap::new(),
            )
        };
        let phases = [
            of(
                Some(&status),
                Some(&done),
                &build(BuildStage::Done(Err(failed.clone()))),
            ),
            of(
                Some(&status),
                Some(&switch(Stage::Done(Err(SwitchError::Unconfirmed)))),
                &none,
            ),
            of(Some(&status), Some(&switch(Stage::Confirming)), &none),
            of(Some(&status), None, &build(BuildStage::Building)),
            of(Some(&status), None, &none),
            of(None, Some(&done), &none),
            of(Some(&applying), Some(&done), &none),
            of(Some(&loading), Some(&done), &none),
            of(Some(&status), Some(&done), &none),
        ];
        let expected = [
            Phase::Unbuilt {
                path: system.path.clone(),
                reason: failed,
            },
            Phase::Reverted(SwitchError::Unconfirmed),
            Phase::Switching(Stage::Confirming),
            Phase::Building(system.path.clone()),
            Phase::Fetching,
            Phase::Silent,
            Phase::Applying(None),
            Phase::Waiting {
                component: first,
                state: State::Loading,
            },
            Phase::Runs,
        ];
        assert_eq!(phases, expected);
    }

    #[test]
    fn a_moment_is_a_timestamp_or_a_positive_span_before_now() {
        let since: Timestamp = "2026-12-01T00:00:00Z".parse().expect("a timestamp");
        let at = "2026-12-01T00:00:00Z".parse::<Moment>();
        assert_eq!(at.ok(), Some(Moment::At(since)));
        let ago = "1h 30m".parse::<Moment>();
        assert_eq!(ago.ok(), Some(Moment::Ago(SignedDuration::from_mins(90))));
        for refused in ["", "yesterday", "0s", "-1h", "2026-12-01"] {
            let parsed = refused.parse::<Moment>();
            assert_matches!(parsed, Err(ParseError { .. }), "{refused}");
        }
    }

    #[test]
    fn logs_select_a_hosts_lines_between_two_times() {
        let since: Timestamp = "2026-12-01T00:00:00Z".parse().expect("a timestamp");
        let hour = SignedDuration::from_hours(1);
        let (until, now) = (since + hour, since + hour * 2);
        let query = Query {
            host: GUEST,
            component: None,
            since: Some(Moment::At(since)),
            until: Some(Moment::Ago(hour)),
            follow: false,
        };
        let line = Diagnostic {
            component: SITE,
            line: "listening".into(),
            lost: 0,
        };
        let second = SignedDuration::from_secs(1);
        let times = [since - second, since, until, until + second];
        let selected = times.map(|time| query.selects(&GUEST, &line, time, now));
        assert_eq!(selected, [false, true, true, false]);
        assert!(!query.selects(&CLOUD, &line, since, now));
    }
}
