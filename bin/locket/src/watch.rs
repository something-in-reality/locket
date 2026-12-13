//! What the hosts publish on the log, as a person reads it: each host's [`Standing`] toward the
//! declaration, from its kernel's status, its switch and its builder's builds; `status`, which
//! shows it once or as it changes; a deploy's [`follow`], which shows each change until every
//! host stands; and `logs`, the lines a host's components wrote to standard error.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::StreamExt as _;
use jiff::{SignedDuration, Timestamp};
use kernel::Kernel;
use schema::Name;
use schema::declaration::{Built, Declaration};
use schema::kernel::{Diagnostic, State, Status};
use schema::log::{Followed, Item, Log as _, Start};
use schema::nix::{Build, BuildError, BuildStage, Stage, StorePath, Switch, SwitchError};
use tokio::time::Instant;

use crate::deploy::Refusal;
use crate::line::Line;
use crate::operator::{Within, reached};
use crate::{Exit, Machine, Operator, key};

/// How long a deploy follows the hosts while none of them moves: twice what a switch waits for
/// its confirmation, ten minutes, so that a switch that reverts, by a second boot where it was
/// booted into, is seen to fail.
pub(crate) const QUIET: Duration = Duration::from_secs(1200);

/// How a host stands toward a declaration: what its switch, its builder's builds and its
/// kernel's status show of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Standing {
    /// The build of a store path it holds failed, for the declaration's serial.
    Unbuilt {
        /// The store path.
        path: StorePath,
        /// Why.
        reason: BuildError,
    },
    /// Its switch to the declaration failed.
    Reverted(SwitchError),
    /// A store path it holds is being built.
    Building(StorePath),
    /// It waits to fetch what it holds.
    Fetching,
    /// Its switch is at a stage.
    Switching(Stage),
    /// Its kernel has published no status.
    Silent,
    /// Its kernel applies another declaration's serial, or none.
    Applying(Option<u64>),
    /// A component it runs does not serve requests yet, and why.
    Waiting {
        /// The component.
        component: Name,
        /// Its state.
        state: State,
    },
    /// It runs the declaration.
    Runs,
}

impl Standing {
    /// Returns how the host `name` of `declaration` stands, by its kernel's `status`, its newest
    /// `switch`, and `builds`, the newest build of each derivation.
    #[must_use]
    pub(crate) fn of(
        declaration: &Declaration,
        name: &Name,
        status: Option<&Status>,
        switch: Option<&Switch>,
        builds: &BTreeMap<StorePath, Build>,
    ) -> Standing {
        let serial = declaration.serial;
        let held: Vec<&Built> = declaration.holds(name).collect();
        let build = |built: &Built| {
            let build = builds.get(&built.derivation.path)?;
            (build.serial >= serial).then_some(build)
        };
        for built in &held {
            if let Some(Build {
                stage: BuildStage::Done(Err(reason)),
                ..
            }) = build(built)
            {
                return Standing::Unbuilt {
                    path: built.path.clone(),
                    reason: reason.clone(),
                };
            }
        }
        let switch = switch.filter(|switch| switch.serial >= serial);
        match switch.map(|switch| &switch.stage) {
            Some(Stage::Done(Err(reason))) => return Standing::Reverted(reason.clone()),
            Some(Stage::Done(Ok(()))) => {}
            Some(stage) => return Standing::Switching(stage.clone()),
            None if held.is_empty() => {}
            None => {
                let building = held.iter().find(|built| {
                    build(built).is_some_and(|build| build.stage == BuildStage::Building)
                });
                return match building {
                    Some(built) => Standing::Building(built.path.clone()),
                    None => Standing::Fetching,
                };
            }
        }
        let Some(status) = status else {
            return Standing::Silent;
        };
        if status.serial != Some(serial) {
            return Standing::Applying(status.serial);
        }
        let placed =
            (declaration.components.iter()).filter(|(_, component)| component.runs_on(name));
        for (component, _) in placed {
            match status.components.get(component) {
                Some(State::Running) => {}
                Some(state) => {
                    return Standing::Waiting {
                        component: component.clone(),
                        state: state.clone(),
                    };
                }
                None => {
                    return Standing::Waiting {
                        component: component.clone(),
                        state: State::Loading,
                    };
                }
            }
        }
        Standing::Runs
    }

    /// Returns whether the host is done, failed, or still on its way.
    #[must_use]
    pub(crate) fn progress(&self) -> Progress {
        match self {
            Standing::Runs => Progress::Done,
            Standing::Unbuilt { .. }
            | Standing::Reverted(_)
            | Standing::Waiting {
                state: State::Restarting(_),
                ..
            } => Progress::Failed,
            Standing::Silent
            | Standing::Building(_)
            | Standing::Fetching
            | Standing::Switching(_)
            | Standing::Applying(_)
            | Standing::Waiting { .. } => Progress::Pending,
        }
    }

    /// Returns the line a deploy prints when `host` reaches this standing.
    #[must_use]
    pub(crate) fn line(&self, host: &Name) -> Line {
        match self {
            Standing::Unbuilt { path, reason } => {
                Line::error(format!("failed to build `{path}` for {host}: {reason}"))
            }
            Standing::Reverted(reason) => Line::error(format!("failed to switch {host}: {reason}")),
            Standing::Building(path) => Line::status("Building", format!("`{path}` for {host}")),
            Standing::Fetching => {
                Line::status("Waiting", format!("for {host} to fetch store paths"))
            }
            Standing::Switching(stage) => match stage {
                Stage::Fetching => Line::status("Fetching", format!("store paths on {host}")),
                Stage::Switching => Line::status("Switching", host.to_string()),
                Stage::Rebooting { .. } => Line::status("Rebooting", host.to_string()),
                Stage::Confirming => Line::status("Confirming", format!("switch of {host}")),
                Stage::Done(_) => Line::status("Switched", host.to_string()),
            },
            Standing::Silent => Line::status("Waiting", format!("for status from {host}")),
            Standing::Applying(Some(serial)) => {
                Line::status("Waiting", format!("for {host} (at serial {serial})"))
            }
            Standing::Applying(None) => {
                Line::status("Waiting", format!("for {host} (no declaration)"))
            }
            Standing::Waiting { component, state } => {
                let on = format!("`{component}` on {host}");
                match state {
                    State::Running => Line::status("Running", on),
                    State::Loading => Line::status("Loading", on),
                    State::Missing { file } => {
                        Line::status("Waiting", format!("for `{file}` ({on})"))
                    }
                    State::Restarting(ended) => Line::error(format!("{on} is restarting: {ended}")),
                    State::Replacing(Some(ended)) => {
                        Line::status("Replacing", format!("{on}: {ended}"))
                    }
                    State::Replacing(None) => Line::status("Replacing", on),
                }
            }
            Standing::Runs => Line::status("Deployed", host.to_string()),
        }
    }
}

impl fmt::Display for Standing {
    /// Writes the standing as the `status` table shows it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Standing::Unbuilt { path, reason } => write!(f, "build of `{path}` failed: {reason}"),
            Standing::Reverted(reason) => write!(f, "switch failed: {reason}"),
            Standing::Building(path) => write!(f, "waiting for build of `{path}`"),
            Standing::Fetching => f.write_str("waiting to fetch store paths"),
            Standing::Switching(stage) => match stage {
                Stage::Fetching => f.write_str("fetching store paths"),
                Stage::Switching => f.write_str("switching"),
                Stage::Rebooting { .. } => f.write_str("rebooting"),
                Stage::Confirming => f.write_str("confirming switch"),
                Stage::Done(_) => f.write_str("switched"),
            },
            Standing::Silent => f.write_str("no status"),
            Standing::Applying(Some(serial)) => write!(f, "at serial {serial}"),
            Standing::Applying(None) => f.write_str("no declaration"),
            Standing::Waiting { component, state } => write!(f, "`{component}` {}", Said(state)),
            Standing::Runs => f.write_str("running"),
        }
    }
}

/// A component's state as the `status` table shows it.
struct Said<'a>(&'a State);

impl fmt::Display for Said<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            State::Running => f.write_str("running"),
            State::Loading => f.write_str("loading"),
            State::Missing { file } => write!(f, "waiting for `{file}`"),
            State::Restarting(ended) => write!(f, "restarting: {ended}"),
            State::Replacing(Some(ended)) => write!(f, "being replaced: {ended}"),
            State::Replacing(None) => f.write_str("being replaced"),
        }
    }
}

/// Whether a host is done, failed, or still on its way to a declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    /// It runs the declaration.
    Done,
    /// It is still on its way.
    Pending,
    /// A build, its switch or a component failed.
    Failed,
}

/// Returns how following ends from the progress of each host: failed if one failed, else
/// converged; `None` while one is pending.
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

/// What following a deploy has shown of each host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Following {
    shown: BTreeMap<Name, Standing>,
}

impl Following {
    /// Folds in `standings`, read `quiet` after a host last moved: returns the line of each
    /// host whose standing changed, and how following ends, `None` while a host is on its way.
    /// A host of `unmade` is failed, and has no line. Following ends unfinished once [`QUIET`]
    /// passes with no host moving.
    pub(crate) fn fold(
        &mut self,
        standings: &BTreeMap<Name, Standing>,
        unmade: &BTreeSet<Name>,
        quiet: Duration,
    ) -> (Vec<Line>, Option<Exit>) {
        let followed = standings.iter().filter(|(host, _)| !unmade.contains(*host));
        let mut lines = Vec::new();
        for (host, standing) in followed.clone() {
            if self.shown.get(host) != Some(standing) {
                lines.push(standing.line(host));
                self.shown.insert(host.clone(), standing.clone());
            }
        }
        let progress = followed.map(|(_, standing)| standing.progress());
        let progress = progress.chain(unmade.iter().map(|_| Progress::Failed));
        let exit = match verdict(progress) {
            None if lines.is_empty() && quiet >= QUIET => Some(Exit::Unfinished),
            exit => exit,
        };
        (lines, exit)
    }
}

/// The tables of what the hosts publish on the log, kept current: each host's status and newest
/// switch, and each derivation's newest build.
#[derive(Debug)]
struct Tables {
    statuses: Followed<Status, log::Log>,
    switches: Followed<Switch, log::Log>,
    builds: Followed<Build, log::Log>,
}

impl Tables {
    /// Subscribes to the topics of `log`, and folds each to its first bookmark: the tables as
    /// the topics stand.
    async fn read(log: &log::Log) -> Result<Tables, log::Error> {
        let topics = (log.topic(), log.topic(), log.topic());
        let (statuses, switches, builds) =
            tokio::try_join!(topics.0.follow(), topics.1.follow(), topics.2.follow())?;
        Ok(Tables {
            statuses,
            switches,
            builds,
        })
    }

    /// Returns each host of `declaration` with its standing and its status.
    fn standings(&self, declaration: &Declaration) -> BTreeMap<Name, (Standing, Option<Status>)> {
        let (statuses, switches) = (self.statuses.table(), self.switches.table());
        let builds: BTreeMap<StorePath, Build> = (self.builds.table().iter())
            .filter_map(|(_, event)| {
                let build = event.value.clone()?;
                Some((build.derivation.clone(), build))
            })
            .collect();
        (declaration.hosts.keys())
            .map(|host| {
                let status = statuses.get(host).and_then(|event| event.value.clone());
                let switch = switches.get(host).and_then(|event| event.value.clone());
                let standing =
                    Standing::of(declaration, host, status.as_ref(), switch.as_ref(), &builds);
                (host.clone(), (standing, status))
            })
            .collect()
    }

    /// Returns whether an attempt of the declaration of `serial` was rejected: a build of a store
    /// path a host holds, or a host's switch.
    fn rejected(&self, declaration: &Declaration) -> bool {
        let standings = self.standings(declaration);
        standings.values().any(|(standing, _)| {
            matches!(standing, Standing::Unbuilt { .. } | Standing::Reverted(_))
        })
    }

    /// Returns once a table is folded to its subscription's next bookmark; `false` where a
    /// subscription has ended. A table whose fold is cut short keeps the items it read.
    async fn changed(&mut self) -> bool {
        tokio::select! {
            biased;
            changed = self.statuses.changed() => changed.is_ok(),
            changed = self.switches.changed() => changed.is_ok(),
            changed = self.builds.changed() => changed.is_ok(),
        }
    }
}

/// Returns each host's newest status that `log` holds.
///
/// # Errors
///
/// Returns the log's error.
pub(crate) async fn statuses(log: &log::Log) -> Result<BTreeMap<Name, Status>, log::Error> {
    let followed = log.topic::<Status>().follow().await?;
    let statuses = followed.table().iter().filter_map(|(_, event)| {
        let status = event.value.clone()?;
        Some((status.host.clone(), status))
    });
    Ok(statuses.collect())
}

/// Returns whether an attempt of `declaration`'s serial was rejected, as the log of `kernel`
/// holds it.
///
/// # Errors
///
/// Returns [`Refusal::Unreachable`] where the log does not answer.
pub(crate) async fn rejected(kernel: &Kernel, declaration: &Declaration) -> Result<bool> {
    let tables = reached(Tables::read(kernel.log()))
        .await
        .map_err(Refusal::Unreachable)?;
    Ok(tables.rejected(declaration))
}

/// Follows the hosts of `declaration` on the log of `kernel`, each of `unmade` failed, writing
/// each line [`Following::fold`] returns to `out`, until it returns how following ends. Where
/// the tables are not read by [`QUIET`] after a host last moved, following ends unfinished.
///
/// # Errors
///
/// Returns the error of `out`, and [`Refusal::Unreachable`] where the log refuses the read.
pub(crate) async fn follow(
    kernel: &Kernel,
    declaration: &Declaration,
    unmade: &BTreeSet<Name>,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let mut following = Following::default();
    let mut moved = Instant::now();
    loop {
        let read = tokio::time::timeout_at(moved + QUIET, Tables::read(kernel.log()));
        let Ok(tables) = read.await else {
            return Ok(Exit::Unfinished);
        };
        let mut tables = tables.map_err(Refusal::Unreachable)?;
        loop {
            let standings = tables.standings(declaration).into_iter();
            let standings: BTreeMap<Name, Standing> = standings
                .map(|(host, (standing, _))| (host, standing))
                .collect();
            let (lines, exit) = following.fold(&standings, unmade, moved.elapsed());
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

/// How `status` shows what the hosts run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Shown {
    /// Adds each host's system beneath it.
    pub(crate) long: bool,
    /// Shows the hosts again as what the log holds changes, until interrupted.
    pub(crate) watch: bool,
}

/// Returns the table `status` prints of `standings`: a row per host with its version, serial,
/// running components and standing, and with `long`, its system. A second table lists each
/// component that is not running.
fn status_table(
    declaration: &Declaration,
    standings: &BTreeMap<Name, (Standing, Option<Status>)>,
    long: bool,
) -> String {
    let mut header = vec!["HOST", "VERSION", "SERIAL", "RUNNING", "STATE"];
    if long {
        header.push("SYSTEM");
    }
    let mut hosts = vec![header.into_iter().map(str::to_owned).collect::<Vec<_>>()];
    let mut components = Vec::new();
    for (name, (standing, status)) in standings {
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
        let mut row = vec![
            name.to_string(),
            version,
            serial,
            running,
            standing.to_string(),
        ];
        if long {
            let system = (declaration.hosts.get(name)).and_then(|host| host.system.as_ref());
            row.push(system.map_or("-".to_owned(), |system| system.path.to_string()));
        }
        hosts.push(row);
        let stopped = (status.iter().flat_map(|status| &status.components))
            .filter(|(_, state)| **state != State::Running);
        for (component, state) in stopped {
            let row = [
                name.to_string(),
                component.to_string(),
                Said(state).to_string(),
            ];
            components.push(row.to_vec());
        }
    }
    let mut text = table(&hosts);
    if !components.is_empty() {
        let header = ["HOST", "COMPONENT", "STATE"].map(str::to_owned).to_vec();
        components.insert(0, header);
        text.push('\n');
        text.push_str(&table(&components));
    }
    text
}

/// Returns `rows` as lines of columns separated by two spaces, each column as wide as its widest
/// cell, the last unpadded.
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

/// Writes to `out` what each host of the declaration running the locket `locket` that `within`
/// reaches from `machine` runs, beside its standing; with [`Shown::watch`], again each time it
/// changes. Exits converged where each runs it, failed where one failed, and unfinished
/// otherwise.
///
/// # Errors
///
/// Returns [`Refusal::Undeclared`] where no declaration is published,
/// [`Refusal::Unreachable`] where the log does not answer, and the errors of the key, of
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
    let (kernel, declaration) = published(&operator).await?;
    let mut tables = reached(Tables::read(kernel.log()))
        .await
        .map_err(Refusal::Unreachable)?;
    let mut last = None;
    loop {
        let standings = tables.standings(&declaration);
        let table = status_table(&declaration, &standings, shown.long);
        if last.as_ref() != Some(&table) {
            if last.is_some() {
                writeln!(out)?;
            }
            write!(out, "{table}")?;
            last = Some(table);
        }
        if !shown.watch {
            let progress = standings.values().map(|(standing, _)| standing.progress());
            return Ok(verdict(progress).unwrap_or(Exit::Unfinished));
        }
        if !tables.changed().await {
            tables = reached(Tables::read(kernel.log()))
                .await
                .map_err(Refusal::Unreachable)?;
        }
    }
}

/// Starts the operator's kernel with no component, and returns it with the declaration running.
///
/// # Errors
///
/// Returns [`Refusal::Undeclared`] where no declaration is published, and the errors of the
/// kernel and of reading the declaration.
async fn published(operator: &Operator<'_>) -> Result<(Kernel, Declaration)> {
    let kernel = operator.kernel(BTreeMap::new()).await?;
    let (running, _) = operator.running(&kernel).await?;
    let running = running.ok_or(Refusal::Undeclared)?;
    Ok((kernel, running.declaration))
}

/// A time `--since` or `--until` names: a timestamp, or a span before now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// A timestamp, as RFC 3339 writes it.
    At(Timestamp),
    /// A span before now, as `1h` or `30m`.
    Ago(SignedDuration),
}

impl Moment {
    /// Returns the time the moment names, `now` being now.
    fn at(self, now: Timestamp) -> Timestamp {
        match self {
            Moment::At(time) => time,
            Moment::Ago(span) => now.saturating_sub(span).unwrap_or(Timestamp::MIN),
        }
    }
}

impl FromStr for Moment {
    type Err = anyhow::Error;

    /// Parses an RFC 3339 timestamp, or a span before now in hours, minutes and seconds.
    fn from_str(text: &str) -> Result<Moment> {
        if let Ok(time) = text.parse() {
            return Ok(Moment::At(time));
        }
        match text.parse::<SignedDuration>() {
            Ok(span) if span.is_positive() => Ok(Moment::Ago(span)),
            _ => Err(anyhow!(
                "invalid time `{text}`: expected an RFC 3339 timestamp or a span such as `1h`"
            )),
        }
    }
}

/// Which lines `logs` prints: a host's, of one component or every component, between two times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    /// The host.
    pub(crate) host: Name,
    /// The component; every component where `None`.
    pub(crate) component: Option<Name>,
    /// The earliest line's time.
    pub(crate) since: Option<Moment>,
    /// The latest line's time.
    pub(crate) until: Option<Moment>,
    /// Whether to keep printing lines as the log takes them, until interrupted.
    pub(crate) follow: bool,
}

impl Query {
    /// Returns whether the line `diagnostic`, which the kernel of `host` published and the log
    /// took at `time`, is one the query selects, `now` being now.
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

/// Returns the line of `event` of `locket:diagnostic` where `query` selects it, `now` being now:
/// its time to the second, its component and the line, after the count of the component's lines
/// lost before it where there are any. Its host is its author's.
fn line(query: &Query, event: &log::Record, now: Timestamp) -> Option<String> {
    let host = &event.author.placement()?.host;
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

/// Writes to `out` each line the log of the locket `locket` that `within` reaches from
/// `machine` holds that `query` selects; with [`Query::follow`], then each as the log takes it,
/// until interrupted.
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
    let (kernel, _) = published(&operator).await?;
    let log = kernel.log();
    let now = || Timestamp::try_from(kernel.now()).unwrap_or(Timestamp::UNIX_EPOCH);
    let (started, mut live) = (now(), false);
    let events = log.subscribe(&Diagnostic::TOPIC, None, Start::All).await;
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
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use jiff::{SignedDuration, Timestamp};
    use schema::kernel::{Diagnostic, State, Status};
    use schema::nix::{Build, BuildError, BuildStage, Stage, Switch, SwitchError};
    use schema::test::{CLOUD, GUEST, SITE};

    use super::{Following, Moment, QUIET, Query, Standing, verdict};
    use crate::Exit;
    use crate::line::Line;

    #[test]
    fn a_failed_host_makes_the_verdict_failed() {
        let failed = Standing::Reverted(SwitchError::Unconfirmed);
        let progress =
            |standings: &[Standing]| standings.iter().map(Standing::progress).collect::<Vec<_>>();
        let verdicts = [
            verdict(progress(&[Standing::Runs, failed.clone()])),
            verdict(progress(&[Standing::Runs, Standing::Runs])),
            verdict(progress(&[failed, Standing::Fetching])),
        ];
        assert_eq!(verdicts, [Some(Exit::Failed), Some(Exit::Converged), None]);
    }

    #[test]
    fn nothing_moving_for_the_quiet_period_is_unfinished() {
        let standings = BTreeMap::from([(CLOUD, Standing::Fetching), (GUEST, Standing::Runs)]);
        let mut following = Following::default();
        let none = BTreeSet::new();
        let shown = following.fold(&standings, &none, Duration::ZERO);
        let lines = vec![
            Line::status("Waiting", "for cloud to fetch store paths"),
            Line::status("Deployed", "guest"),
        ];
        assert_eq!(shown, (lines, None));
        let before = following.fold(&standings, &none, QUIET - Duration::from_secs(1));
        assert_eq!(before, (Vec::new(), None));
        let quiet = following.fold(&standings, &none, QUIET);
        assert_eq!(quiet, (Vec::new(), Some(Exit::Unfinished)));
    }

    #[test]
    fn a_host_that_moves_begins_the_quiet_period_again() {
        let mut standings = BTreeMap::from([(CLOUD, Standing::Fetching), (GUEST, Standing::Runs)]);
        let mut following = Following::default();
        let none = BTreeSet::new();
        following.fold(&standings, &none, Duration::ZERO);
        standings.insert(CLOUD, Standing::Switching(Stage::Switching));
        let moved = following.fold(&standings, &none, QUIET);
        let line = Line::status("Switching", "cloud");
        assert_eq!(moved, (vec![line], None));
    }

    #[test]
    fn a_host_whose_machine_was_not_made_is_failed() {
        let standings = BTreeMap::from([(CLOUD, Standing::Silent), (GUEST, Standing::Runs)]);
        let mut following = Following::default();
        let folded = following.fold(&standings, &BTreeSet::from([CLOUD]), Duration::ZERO);
        let line = Line::status("Deployed", "guest");
        assert_eq!(folded, (vec![line], Some(Exit::Failed)));
    }

    #[test]
    fn a_hosts_standing_reads_its_switch_then_builds_then_status() {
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
            Standing::of(&declaration, &GUEST, status, switch, builds)
        };
        let standings = [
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
            Standing::Unbuilt {
                path: system.path.clone(),
                reason: failed,
            },
            Standing::Reverted(SwitchError::Unconfirmed),
            Standing::Switching(Stage::Confirming),
            Standing::Building(system.path.clone()),
            Standing::Fetching,
            Standing::Silent,
            Standing::Applying(None),
            Standing::Waiting {
                component: first,
                state: State::Loading,
            },
            Standing::Runs,
        ];
        assert_eq!(standings, expected);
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
