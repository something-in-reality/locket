//! What the hosts publish on the log, as a person reads it: each host's [`Standing`] toward the
//! declaration, from its kernel's status, its switch and its builder's builds; `status`, which
//! shows it once or as it changes; a deploy's [`follow`], which shows each change until every
//! host stands; and `logs`, the lines a host's components wrote to standard error.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::StreamExt as _;
use jiff::{SignedDuration, Timestamp};
use kernel::Kernel;
use log::{Item, Offset, Table};
use schema::Name;
use schema::declaration::{Built, Declaration};
use schema::kernel::{Diagnostic, State, Status};
use schema::nix::{Build, BuildStage, Stage, StorePath, Switch};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::deploy::Refusal;
use crate::{Exit, Line, Mark, Operator, counted};

/// How long a deploy follows the hosts while none of them moves.
pub const QUIET: Duration = Duration::from_secs(600);

/// How a host stands toward a declaration: what its switch, its builder's builds and its
/// kernel's status show of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// The build of a store path it holds failed, for the declaration's serial.
    Unbuilt {
        /// The store path.
        path: StorePath,
        /// Why.
        reason: String,
    },
    /// Its switch to the declaration failed, and it runs the one before.
    Reverted(String),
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
    pub fn of(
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
                        state: State::Waiting("not placed yet".into()),
                    };
                }
            }
        }
        Standing::Runs
    }

    /// Returns what the standing says of the host: done, failed, or on its way.
    #[must_use]
    pub fn mark(&self) -> Mark {
        match self {
            Standing::Runs => Mark::Done,
            Standing::Unbuilt { .. }
            | Standing::Reverted(_)
            | Standing::Waiting {
                state: State::Restarting(_),
                ..
            } => Mark::Failed,
            Standing::Silent => Mark::Silent,
            Standing::Building(_)
            | Standing::Fetching
            | Standing::Switching(_)
            | Standing::Applying(_)
            | Standing::Waiting { .. } => Mark::Working,
        }
    }
}

impl fmt::Display for Standing {
    /// Writes what the standing says of the host.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Standing::Unbuilt { path, reason } => write!(f, "the build of {path} failed: {reason}"),
            Standing::Reverted(reason) => write!(f, "its switch reverted: {reason}"),
            Standing::Building(path) => write!(f, "waiting for the build of {path}"),
            Standing::Fetching => f.write_str("waiting to fetch its store paths"),
            Standing::Switching(stage) => match stage {
                Stage::Fetching => f.write_str("fetching its store paths"),
                Stage::Switching => f.write_str("switching"),
                Stage::Rebooting { .. } => f.write_str("rebooting"),
                Stage::Confirming => f.write_str("confirming its switch"),
                Stage::Done(_) => f.write_str("switched"),
            },
            Standing::Silent => f.write_str("silent"),
            Standing::Applying(Some(serial)) => write!(f, "applies serial {serial}"),
            Standing::Applying(None) => f.write_str("holds no declaration"),
            Standing::Waiting { component, state } => match state {
                State::Running => write!(f, "`{component}` runs"),
                State::Waiting(reason) => write!(f, "`{component}` is waiting: {reason}"),
                State::Restarting(reason) => write!(f, "`{component}` is restarting: {reason}"),
                State::Replacing(reason) => write!(f, "`{component}` is being replaced: {reason}"),
            },
            Standing::Runs => f.write_str("runs it"),
        }
    }
}

/// Returns how following ends once no host is on its way: failed where one failed, else
/// converged; `None` while one is on its way.
pub fn verdict<'a>(standings: impl IntoIterator<Item = &'a Standing>) -> Option<Exit> {
    let marks: Vec<Mark> = standings.into_iter().map(Standing::mark).collect();
    if marks
        .iter()
        .any(|mark| matches!(mark, Mark::Working | Mark::Silent))
    {
        return None;
    }
    Some(if marks.contains(&Mark::Failed) {
        Exit::Failed
    } else {
        Exit::Converged
    })
}

/// The tables of what the hosts publish on the log, kept current: each host's status and newest
/// switch, and each derivation's newest build.
#[derive(Debug, Clone)]
struct Tables {
    statuses: watch::Receiver<Table<Status>>,
    switches: watch::Receiver<Table<Switch>>,
    builds: watch::Receiver<Table<Build>>,
}

impl Tables {
    /// Reads the tables of `log`.
    async fn read(log: &log::Log) -> Result<Tables, log::Error> {
        let topics = (
            log.topic::<Status>(),
            log.topic::<Switch>(),
            log.topic::<Build>(),
        );
        let (statuses, switches, builds) =
            tokio::try_join!(topics.0.table(), topics.1.table(), topics.2.table())?;
        Ok(Tables {
            statuses,
            switches,
            builds,
        })
    }

    /// Returns each host of `declaration` with its standing and its status.
    fn standings(&self, declaration: &Declaration) -> BTreeMap<Name, (Standing, Option<Status>)> {
        let (statuses, switches) = (self.statuses.borrow(), self.switches.borrow());
        let builds: BTreeMap<StorePath, Build> = (self.builds.borrow().iter())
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

    /// Returns once a table has changed since this was last returned; `false` where a table no
    /// longer follows its topic.
    async fn changed(&mut self) -> bool {
        tokio::select! {
            changed = self.statuses.changed() => changed.is_ok(),
            changed = self.switches.changed() => changed.is_ok(),
            changed = self.builds.changed() => changed.is_ok(),
        }
    }
}

/// Returns whether an attempt of `declaration`'s serial was rejected, as the log of `kernel`
/// holds it.
///
/// # Errors
///
/// Returns [`Refusal::Unreachable`] where the log does not answer.
pub(crate) async fn rejected(kernel: &Kernel, declaration: &Declaration) -> Result<bool> {
    let tables = Tables::read(kernel.log())
        .await
        .map_err(Refusal::Unreachable)?;
    Ok(tables.rejected(declaration))
}

/// Follows the hosts of `declaration` on the log of `kernel` until each runs it or has failed,
/// writing each host's standing to `out` as it changes; unfinished once [`QUIET`] passes with no
/// host moving.
///
/// # Errors
///
/// Returns the error of `out`.
pub(crate) async fn follow(
    kernel: &Kernel,
    declaration: &Declaration,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let mut shown: BTreeMap<Name, Standing> = BTreeMap::new();
    let mut quiet = Instant::now() + QUIET;
    loop {
        let Ok(mut tables) = Tables::read(kernel.log()).await else {
            if Instant::now() > quiet {
                return Ok(Exit::Unfinished);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        };
        loop {
            let standings = tables.standings(declaration);
            for (host, (standing, _)) in &standings {
                if shown.get(host) != Some(standing) {
                    writeln!(
                        out,
                        "{}",
                        Line::new(standing.mark(), format!("{host}: {standing}"))
                    )?;
                    shown.insert(host.clone(), standing.clone());
                    quiet = Instant::now() + QUIET;
                }
            }
            if let Some(exit) = verdict(standings.values().map(|(standing, _)| standing)) {
                return Ok(exit);
            }
            tokio::select! {
                changed = tables.changed() => if !changed { break },
                () = tokio::time::sleep_until(quiet) => return Ok(Exit::Unfinished),
            }
        }
    }
}

/// How `status` shows what the hosts run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shown {
    /// Adds each host's system beneath it.
    pub long: bool,
    /// Shows the hosts again as what the log holds changes, until interrupted.
    pub watch: bool,
}

/// Returns the lines `status` shows of `standings`: each host's version, serial and running
/// components beside its standing, each component that does not run, and where `long`, the
/// system `declaration` states of it.
fn status_lines(
    declaration: &Declaration,
    standings: &BTreeMap<Name, (Standing, Option<Status>)>,
    long: bool,
) -> Vec<Line> {
    let mut lines = Vec::new();
    for (name, (standing, status)) in standings {
        let mut text = format!("{name}: ");
        match status {
            Some(status) => {
                let running = (status.components.values())
                    .filter(|state| **state == State::Running)
                    .count();
                let total = counted(status.components.len(), "component");
                let serial = status
                    .serial
                    .map_or("no serial".to_owned(), |serial| format!("serial {serial}"));
                text.push_str(&format!(
                    "{}, {serial}, {running} of {total} running",
                    status.version
                ));
                if *standing != Standing::Runs {
                    text.push_str(&format!(", {standing}"));
                }
            }
            None => text.push_str(&standing.to_string()),
        }
        lines.push(Line::new(standing.mark(), text));
        let below = status.iter().flat_map(|status| &status.components);
        for (component, state) in below {
            let (mark, said) = match state {
                State::Running => continue,
                State::Waiting(reason) => (Mark::Working, format!("is waiting: {reason}")),
                State::Restarting(reason) => (Mark::Failed, format!("is restarting: {reason}")),
                State::Replacing(reason) => (Mark::Working, format!("is being replaced: {reason}")),
            };
            lines.push(Line::new(mark, format!("{name}: `{component}` {said}")));
        }
        let system = declaration
            .hosts
            .get(name)
            .and_then(|host| host.system.as_ref());
        if let Some(system) = system.filter(|_| long) {
            lines.push(Line::new(
                Mark::Same,
                format!("{name}: system {}", system.path),
            ));
        }
    }
    lines
}

/// Writes to `out` what each host of the declaration running runs, beside its standing; with
/// [`Shown::watch`], again each time it changes. Exits converged where each runs it, failed where
/// one failed, and unfinished otherwise.
///
/// # Errors
///
/// Returns [`Refusal::Undeclared`] where no declaration is published,
/// [`Refusal::Unreachable`] where the log does not answer, and the errors of the kernel and
/// `out`.
pub async fn status(
    operator: &Operator,
    shown: Shown,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let (kernel, declaration) = published(operator).await?;
    let mut tables = Tables::read(kernel.log())
        .await
        .map_err(Refusal::Unreachable)?;
    let mut last = None;
    loop {
        let standings = tables.standings(&declaration);
        let lines = status_lines(&declaration, &standings, shown.long);
        if last.as_ref() != Some(&lines) {
            if last.is_some() {
                writeln!(out)?;
            }
            for line in &lines {
                writeln!(out, "{line}")?;
            }
            last = Some(lines);
        }
        if !shown.watch {
            let standings = standings.values().map(|(standing, _)| standing);
            return Ok(verdict(standings).unwrap_or(Exit::Unfinished));
        }
        if !tables.changed().await {
            tables = Tables::read(kernel.log())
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
async fn published(operator: &Operator) -> Result<(Kernel, Declaration)> {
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
                "invalid time `{text}`: neither an RFC 3339 timestamp nor a span such as `1h`"
            )),
        }
    }
}

/// Which lines `logs` prints: a host's, of one component or every component, between two times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// The host.
    pub host: Name,
    /// The component; every component where `None`.
    pub component: Option<Name>,
    /// The earliest line's time.
    pub since: Option<Moment>,
    /// The latest line's time.
    pub until: Option<Moment>,
    /// Whether to keep printing lines as the log takes them, until interrupted.
    pub follow: bool,
}

impl Query {
    /// Returns whether the line `diagnostic`, which the log took at `time`, is one the query
    /// selects, `now` being now.
    fn selects(&self, diagnostic: &Diagnostic, time: Timestamp, now: Timestamp) -> bool {
        diagnostic.host == self.host
            && (self.component.as_ref()).is_none_or(|component| *component == diagnostic.component)
            && self.since.is_none_or(|since| time >= since.at(now))
            && self.until.is_none_or(|until| time <= until.at(now))
    }
}

/// Returns the line of `event` of `locket:diagnostic` where `query` selects it, `now` being now:
/// its time to the second, its component and the line.
fn line(query: &Query, event: &log::Record, now: Timestamp) -> Option<String> {
    let diagnostic = schema::decode::<Diagnostic>(event.value.as_deref()?).ok()?;
    let millisecond = i64::try_from(event.time).ok()?;
    let time = Timestamp::from_millisecond(millisecond).ok()?;
    query
        .selects(&diagnostic, time, now)
        .then(|| format!("{time:.0} {}: {}", diagnostic.component, diagnostic.line))
}

/// Writes to `out` each line the log holds that `query` selects; with [`Query::follow`], then
/// each as the log takes it, until interrupted.
///
/// # Errors
///
/// As [`status`].
pub async fn logs(
    operator: &Operator,
    query: &Query,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    use schema::Event as _;
    let (kernel, _) = published(operator).await?;
    let log = kernel.log();
    let (started, mut live) = (Timestamp::now(), false);
    let mut events = std::pin::pin!(log.subscribe(&Diagnostic::TOPIC, Offset::default()));
    while let Some(item) = events.next().await {
        match item.map_err(Refusal::Unreachable)? {
            Item::Record(event) => {
                let now = if live { Timestamp::now() } else { started };
                if let Some(line) = line(query, &event, now) {
                    writeln!(out, "{line}")?;
                }
            }
            Item::Live if !query.follow => break,
            Item::Live => live = true,
        }
    }
    Ok(Exit::Converged)
}

/// Returns the hosts of `declaration` that have not answered, in `kept`, that they keep its
/// serial: those it is handed to.
pub(crate) fn behind(declaration: &Declaration, kept: &BTreeMap<Name, Option<u64>>) -> Vec<Name> {
    let current = |host: &Name| kept.get(host).copied().flatten() == Some(declaration.serial);
    let hosts = declaration.hosts.keys();
    hosts.filter(|host| !current(host)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use schema::Principal;
    use schema::declaration::{Component, Grants, Host, Platform, Source, World};
    use schema::nix::Derivation;

    use super::*;

    fn system() -> Built {
        Built {
            path: StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system".into()),
            derivation: Derivation {
                path: StorePath("/nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system.drv".into()),
                platform: Platform::X86_64Linux,
            },
        }
    }

    /// Serial 2 of the host `exeter`, with a system, running `site`.
    fn declaration() -> Declaration {
        let site = Component {
            source: Source::Release,
            world: World::default(),
            hosts: vec![Name::from_static("exeter")],
            hostnames: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        };
        let exeter = Host {
            id: iroh_base::SecretKey::from_bytes(&[1; 32])
                .public()
                .to_string()
                .parse()
                .expect("an endpoint id is a host's id"),
            platform: Platform::X86_64Linux,
            system: Some(system()),
            machine: None,
            objects: None,
            hostnames: BTreeMap::new(),
        };
        Declaration {
            locket: Name::from_static("home"),
            serial: 2,
            hosts: BTreeMap::from([(Name::from_static("exeter"), exeter)]),
            logs: vec![Name::from_static("exeter")],
            objects: vec![Name::from_static("exeter")],
            builders: vec![Name::from_static("exeter")],
            edges: Vec::new(),
            components: BTreeMap::from([(Name::from_static("site"), site)]),
            topics: BTreeMap::new(),
        }
    }

    fn switch(serial: u64, stage: Stage) -> Switch {
        Switch {
            host: Name::from_static("exeter"),
            serial,
            system: Some(system().path),
            stage,
        }
    }

    fn status(serial: u64, site: State) -> Status {
        Status {
            host: Name::from_static("exeter"),
            version: "1.0.0".into(),
            serial: Some(serial),
            components: BTreeMap::from([(Name::from_static("site"), site)]),
        }
    }

    fn build(stage: BuildStage) -> BTreeMap<StorePath, Build> {
        let derivation = system().derivation.path;
        let build = Build {
            derivation: derivation.clone(),
            serial: 2,
            stage,
        };
        BTreeMap::from([(derivation, build)])
    }

    // A host goes through its system's build and its switch to its kernel's status, each step a
    // standing; it stands once it runs the declaration's serial and each component, and a failed
    // build or a reverted switch of the serial fails it.
    #[test]
    fn a_host_is_followed_from_its_build_and_switch_to_its_components() {
        let declaration = declaration();
        let exeter = Name::from_static("exeter");
        let none = BTreeMap::new();
        let stood = |status: Option<&Status>, switch: Option<&Switch>, builds| {
            let standing = Standing::of(&declaration, &exeter, status, switch, builds);
            let line = Line::new(standing.mark(), format!("exeter: {standing}"));
            (
                anstream::adapter::strip_str(&line.to_string()).to_string(),
                verdict([&standing]),
            )
        };
        let steps = [
            stood(None, None, &none),
            stood(None, None, &build(BuildStage::Building)),
            stood(None, Some(&switch(1, Stage::Done(Ok(())))), &none),
            stood(None, Some(&switch(2, Stage::Switching)), &none),
            stood(None, Some(&switch(2, Stage::Done(Ok(())))), &none),
            stood(
                Some(&status(1, State::Running)),
                Some(&switch(2, Stage::Done(Ok(())))),
                &none,
            ),
            stood(
                Some(&status(2, State::Waiting("its source".into()))),
                Some(&switch(2, Stage::Done(Ok(())))),
                &none,
            ),
            stood(
                Some(&status(2, State::Running)),
                Some(&switch(2, Stage::Done(Ok(())))),
                &none,
            ),
            stood(None, None, &build(BuildStage::Done(Err("exit 1".into())))),
            stood(
                None,
                Some(&switch(2, Stage::Done(Err("unit failed".into())))),
                &none,
            ),
        ];
        let seen: String = steps.iter().map(|(line, _)| format!("{line}\n")).collect();
        expect![[r#"
            … exeter: waiting to fetch its store paths
            … exeter: waiting for the build of /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system
            … exeter: waiting to fetch its store paths
            … exeter: switching
            ○ exeter: silent
            … exeter: applies serial 1
            … exeter: `site` is waiting: its source
            ✓ exeter: runs it
            ✗ exeter: the build of /nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system failed: exit 1
            ✗ exeter: its switch reverted: unit failed
        "#]]
        .assert_eq(&seen);
        let verdicts: Vec<Option<Exit>> = steps.iter().map(|(_, verdict)| *verdict).collect();
        assert_eq!(
            verdicts,
            [
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(Exit::Converged),
                Some(Exit::Failed),
                Some(Exit::Failed),
            ]
        );
    }

    // A declaration is handed to each of its hosts but those that answered that they keep its
    // serial.
    #[test]
    fn a_declaration_is_handed_to_each_host_that_has_not_answered_that_it_keeps_it() {
        let mut declaration = declaration();
        declaration.hosts.insert(
            Name::from_static("york"),
            declaration.hosts[&Name::from_static("exeter")].clone(),
        );
        let kept = BTreeMap::from([(Name::from_static("exeter"), Some(2))]);
        assert_eq!(behind(&declaration, &kept), [Name::from_static("york")]);
        assert_eq!(behind(&declaration, &BTreeMap::new()).len(), 2);
    }

    // A moment is a timestamp or a positive span before now.
    #[test]
    fn a_moment_is_a_timestamp_or_a_span_before_now() {
        let now: Timestamp = "2026-12-03T10:00:00Z".parse().expect("a timestamp");
        let at = |text: &str| text.parse::<Moment>().expect(text).at(now);
        assert_eq!(
            at("2026-12-03T09:00:00Z"),
            now - SignedDuration::from_hours(1)
        );
        assert_eq!(at("1h"), now - SignedDuration::from_hours(1));
        assert_eq!(at("1h 30m"), now - SignedDuration::from_mins(90));
        for refused in ["", "-1h", "0s", "yesterday"] {
            assert!(refused.parse::<Moment>().is_err(), "{refused}");
        }
    }

    // A query selects its host's lines, of its component, between its times; each is a line of
    // its time, its component and what the component wrote.
    #[test]
    fn a_query_selects_a_host_s_lines_of_a_component_between_two_times() {
        use schema::Event as _;
        let now: Timestamp = "2026-12-03T10:00:00Z".parse().expect("a timestamp");
        let event = |host: &str, component: &str, time: &str| {
            let diagnostic = Diagnostic {
                host: host.parse().expect("a name"),
                component: component.parse().expect("a name"),
                line: "failed to fold the log".into(),
            };
            let time: Timestamp = time.parse().expect("a time");
            log::Record {
                topic: Diagnostic::TOPIC,
                offset: Offset::from(1),
                key: String::new(),
                value: Some(schema::encode(&diagnostic)),
                author: Principal::Anonymous,
                time: u64::try_from(time.as_millisecond()).expect("after the epoch"),
            }
        };
        let query = Query {
            host: Name::from_static("exeter"),
            component: Some(Name::from_static("log")),
            since: Some(Moment::Ago(SignedDuration::from_hours(1))),
            until: None,
            follow: false,
        };
        let selected = |event: log::Record| line(&query, &event, now);
        assert!(selected(event("york", "log", "2026-12-03T09:30:00Z")).is_none());
        assert!(selected(event("exeter", "blob", "2026-12-03T09:30:00Z")).is_none());
        assert!(selected(event("exeter", "log", "2026-12-03T08:30:00Z")).is_none());
        let shown = selected(event("exeter", "log", "2026-12-03T09:30:00.5Z"));
        expect![[r#"Some("2026-12-03T09:30:00Z log: failed to fold the log")"#]]
            .assert_eq(&format!("{shown:?}"));
    }
}
