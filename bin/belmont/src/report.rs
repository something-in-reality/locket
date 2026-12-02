//! The machines' lines, as `plan`, `apply` and `status` print them.
//!
//! - [`plans`]: the plans of the two sections, the machines' ([`Machines`]) each host's line
//!   against the newest `Declaration` ([`planned`]), with their totals; and [`questions`], what
//!   `apply` would ask.
//! - [`line`]: a host's line from the log's folds: its progress toward the system the newest
//!   `Declaration` names for it, a failure with its whole error, then the system its newest
//!   successful `Status` runs and since when. `status` prints it for every host; `apply` follows
//!   the cluster ([`follow`]) and prints it for each host it waits for ([`Report`]) each time the
//!   host's progress changes, and when [`QUIET`] passes.
//! - [`Summary`]: what an `apply` did, its last line.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display};

use anstream::eprintln;
use anyhow::{Context as _, Result, anyhow};
use declaration::CLUSTERS;
use identity::{EndpointId, Host, Id, Name};
use log::{Offset, Record};
use nix::System;
use protocol::fold::Ref;
use protocol::{Change, Declaration, Diagnostic, Folds, Outcome, Progress};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use crate::apply::QUIET;
use crate::credentials::Held;
use crate::layout::{self, Count, Detail, Heading, Layout, Line, Mark, Table};
use crate::live::{Bar, Live};

/// The newest diagnostic `apply` has heard since its declaration from each author it hears.
pub(crate) type Diagnostics = BTreeMap<EndpointId, Record<Diagnostic>>;

/// What an `apply` did, as its last line says: the sections that failed, how each host it waited
/// for ended, and each change to the services.
#[derive(Debug, Default)]
pub(crate) struct Summary {
    pub(crate) failed: BTreeSet<&'static str>,
    pub(crate) hosts: Count,
    pub(crate) changes: Count,
}

impl Summary {
    /// Returns the run's mark: failed when a section, a host or a change failed; in progress when
    /// a host is; done otherwise.
    fn mark(&self) -> Mark {
        let failures = self.hosts.of(Mark::Failed) + self.changes.of(Mark::Failed);
        if !self.failed.is_empty() || failures > 0 {
            Mark::Failed
        } else if self.hosts.of(Mark::Working) > 0 {
            Mark::Working
        } else {
            Mark::Done
        }
    }
}

impl Display for Summary {
    /// Writes `<mark> <counts>`: each section that failed, then each count that is not zero,
    /// joined by ` · `, or `no changes`; as `✓ 2 hosts running · 5 changes`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (hosts, changes) = (&self.hosts, &self.changes);
        let counts = [
            counted(hosts.of(Mark::Failed), "host", " failed"),
            counted(changes.of(Mark::Failed), "change", " failed"),
            counted(hosts.of(Mark::Done), "host", " running"),
            counted(hosts.of(Mark::Working), "host", " pending"),
            counted(changes.of(Mark::Done), "change", ""),
            counted(changes.of(Mark::Left), "change", " left"),
        ];
        let parts: Vec<String> = self
            .failed
            .iter()
            .map(|section| format!("{section} failed"))
            .chain(counts.into_iter().flatten())
            .collect();
        let parts = if parts.is_empty() {
            String::from("no changes")
        } else {
            parts.join(" · ")
        };
        write!(f, "{} {parts}", self.mark())
    }
}

/// Returns `<count> <noun><state>`, the noun agreeing in number, or `None` when `count` is zero.
fn counted(count: usize, noun: &str, state: &str) -> Option<String> {
    let plural = if count == 1 { "" } else { "s" };
    (count > 0).then(|| format!("{count} {noun}{plural}{state}"))
}

/// Returns `system` as `host`'s line shows it: its short store path without the
/// `nixos-system-<host>-` or `darwin-system-` its name starts with, as `26.11 (rb1q4nif)`.
pub(crate) fn version(host: &Name, system: &System) -> String {
    let short = system.store_path().short().to_string();
    let nixos = format!("nixos-system-{host}-");
    [nixos.as_str(), "darwin-system-"]
        .into_iter()
        .find_map(|prefix| short.strip_prefix(prefix))
        .unwrap_or(&short)
        .to_owned()
}

/// Returns `word` with a store path in it named by its name alone, without the store's
/// directory, the digest and a derivation's `.drv`: `'/nix/store/<digest>-belmont-0.64.0.drv'`
/// as `'belmont-0.64.0'`.
fn stored(word: &str) -> String {
    let Some((before, path)) = word.split_once("/nix/store/") else {
        return word.to_owned();
    };
    let name = path.get(33..).unwrap_or(path);
    let (name, after) = name
        .find(['\'', '"', ':', ','])
        .map_or((name, ""), |end| name.split_at(end));
    let name = name.strip_suffix(".drv").unwrap_or(name);
    format!("{before}{name}{after}")
}

impl From<Change> for Mark {
    fn from(change: Change) -> Mark {
        match change {
            Change::New => Mark::New,
            Change::Changes => Mark::Change,
            Change::Removed => Mark::Remove,
            Change::Unchanged => Mark::Unchanged,
        }
    }
}

impl From<&Progress> for Mark {
    fn from(progress: &Progress) -> Mark {
        match progress {
            Progress::Pending | Progress::Built => Mark::Working,
            Progress::Running => Mark::Done,
            Progress::Failed(_) => Mark::Failed,
        }
    }
}

/// Returns `host`'s line in a plan, whose system `system` is `change` against the newest
/// `Declaration`: `new guest` and the system's short hash for a guest this Mac creates, `new` and
/// the hash for a new host; `changes`, what changes, and the hash for a host whose changes read;
/// and otherwise the system's version and short hash. A host whose credential `apply` rewrites
/// changes, and says `credential`; one whose credential went unchecked says why.
pub(crate) fn planned(
    host: &Name,
    change: Change,
    system: &System,
    guest: bool,
    changes: Option<&[String]>,
    credential: Option<&Held>,
) -> Line {
    let mark = if guest { Mark::New } else { change.into() };
    let mark = match (mark, credential) {
        (Mark::Unchanged, Some(Held::Differs)) => Mark::Change,
        _ => mark,
    };
    let credential = match credential {
        Some(Held::Differs) => Some(Detail::text("credential")),
        Some(Held::Unreached(why)) => Some(Detail::Text(format!("credential unchecked: {why}"))),
        Some(Held::Same) | None => None,
    };
    let hash = system.store_path().short().to_string();
    let hash = hash
        .rsplit_once(' ')
        .map_or(hash.as_str(), |(_, hash)| hash);
    let detail = match (mark, changes) {
        (Mark::New, _) if guest => Detail::Text(format!("new guest {hash}")),
        (Mark::New, _) => Detail::Text(format!("new {hash}")),
        (Mark::Change, Some([changes @ .., last])) => {
            let last = format!("{last} {hash}");
            Detail::Items(changes.iter().cloned().chain([last]).collect())
        }
        _ => Detail::Text(version(host, system)),
    };
    let line = Line::new(mark, host.as_str().into()).with(detail);
    credential.into_iter().fold(line, Line::with)
}

/// Returns the line of the Mac `host`, whose process has never reported: nothing builds its
/// system until `belmont apply` runs on the Mac.
pub(crate) fn unreported(host: &Name) -> Line {
    let detail = "no status from its process; run `belmont apply` on the Mac";
    Line::new(Mark::Left, host.as_str().into()).with(Detail::text(detail))
}

/// Returns the line of `host`, named `name`, from `folds`: a Mac whose process has never
/// reported as [`unreported`]; else its progress toward the system the newest declaration names
/// for it, building, switching, running, or failed with its whole error, or that none is
/// declared; then the system its newest successful `Status` runs, since that record's time as
/// `layout` shows it.
pub(crate) fn line(name: &Name, host: Id<Host>, folds: &Ref<'_>, layout: &Layout) -> Line {
    if folds.unreported(host) {
        return unreported(name);
    }
    let line = match folds.progress(host) {
        Some(progress) => {
            let line = Line::new((&progress).into(), name.as_str().into());
            match progress {
                Progress::Pending => line.with(Detail::text("building")),
                Progress::Built => line.with(Detail::text("switching")),
                Progress::Running => line,
                Progress::Failed(failure) => line.with(Detail::Text(failure.to_string())),
            }
        }
        None => {
            Line::new(Mark::Left, name.as_str().into()).with(Detail::text("no system declared"))
        }
    };
    match folds.running(host) {
        Some(record) => line.with(Detail::Text(format!(
            "{} since {}",
            version(name, &record.payload.system),
            layout.time(record.time)
        ))),
        None => line,
    }
}

/// What `apply` waits for once it has appended: the declaration's offset, and each host it waits
/// for.
#[derive(Debug)]
pub(crate) struct Report {
    declaration: Offset,
    hosts: BTreeMap<Name, Waited>,
}

/// A host `apply` waits for: its id, its builder, and the progress last printed.
#[derive(Debug)]
struct Waited {
    id: Id<Host>,
    builder: Option<Id<Host>>,
    progress: Progress,
}

impl Report {
    /// Returns the report of the declaration at `declaration` over `hosts`, each with its id and
    /// its builder, and each pending.
    pub(crate) fn new(
        declaration: Offset,
        hosts: impl Iterator<Item = (Name, Id<Host>, Option<Id<Host>>)>,
    ) -> Report {
        let hosts = hosts.map(|(host, id, builder)| {
            let progress = Progress::Pending;
            (
                host,
                Waited {
                    id,
                    builder,
                    progress,
                },
            )
        });
        Report {
            declaration,
            hosts: hosts.collect(),
        }
    }

    /// Returns the [`line`] from `folds` of each host whose progress changed, or under `pending`
    /// of every host still on its way, laid out for `layout`; none until the report's
    /// declaration is the newest the folds hold.
    fn lines(&mut self, folds: &Ref<'_>, layout: &Layout, pending: bool) -> Vec<(Name, Line)> {
        let newest = folds.declaration().map(|newest| newest.offset);
        if newest != Some(self.declaration) {
            return Vec::new();
        }
        let mut lines = Vec::new();
        for (host, waited) in &mut self.hosts {
            if waited.progress.is_final() {
                continue;
            }
            let Some(progress) = folds.progress(waited.id) else {
                continue;
            };
            if pending || progress != waited.progress {
                lines.push((host.clone(), line(host, waited.id, folds, layout)));
                waited.progress = progress;
            }
        }
        lines
    }

    /// Returns what `host` is doing in its phase, the first line of the newest diagnostic from
    /// `diagnostics` that tells of it: its builder's while it builds, its own while it switches;
    /// each store path named by its name alone.
    fn step(&self, host: &Name, diagnostics: &Diagnostics) -> Option<String> {
        let waited = self.hosts.get(host)?;
        let author = match waited.progress {
            Progress::Pending => waited.builder.unwrap_or(waited.id),
            _ => waited.id,
        };
        let newest = diagnostics.get(&EndpointId::from(author))?;
        let line = newest.payload.message.lines().next()?;
        Some(line.split(' ').map(stored).collect::<Vec<_>>().join(" "))
    }

    /// Returns the mark of each host's progress.
    pub(crate) fn marks(&self) -> impl Iterator<Item = Mark> + '_ {
        self.hosts.values().map(|waited| (&waited.progress).into())
    }

    /// Returns how the report's hosts stand together.
    fn outcome(&self) -> Outcome {
        self.hosts.values().map(|waited| &waited.progress).collect()
    }
}

/// The folds `apply` follows once it has appended: the log's, and the diagnostics of the hosts
/// it waits for.
pub(crate) struct Followed {
    pub(crate) folds: Folds,
    pub(crate) diagnostics: watch::Receiver<Diagnostics>,
}

/// Follows `followed`, each of `report`'s hosts a bar of `live` in `table` showing its phase and
/// its step, until every host is running or failed, a newer declaration supersedes the report's,
/// [`QUIET`] passes with nothing heard, or `interrupt` ends, the terminal's interrupt; each bar
/// settles into its host's [`line`], laid out for `layout`. Returns how the report's hosts then
/// stand, or `None` after an interrupt.
///
/// # Errors
///
/// The log's connection closing, and the interrupt failing to be listened for.
pub(crate) async fn follow(
    report: &mut Report,
    live: &Live,
    table: Table,
    layout: &Layout,
    followed: Followed,
    interrupt: impl Future<Output = std::io::Result<()>>,
) -> Result<Option<Outcome>> {
    let Followed {
        mut folds,
        mut diagnostics,
    } = followed;
    let mut bars: BTreeMap<Name, Bar> = report
        .hosts
        .keys()
        .map(|host| {
            let bar = live.bar(table, &host.as_str().into(), "building");
            (host.clone(), bar)
        })
        .collect();
    tokio::pin!(interrupt);
    let mut deadline = Instant::now() + QUIET;
    let mut heard = None;
    loop {
        let changed = report.lines(&folds.borrow(), layout, false);
        if !changed.is_empty() {
            deadline = Instant::now() + QUIET;
        }
        for (host, line) in changed {
            match (line.mark, bars.get_mut(&host)) {
                (Mark::Working, Some(bar)) => bar.phase(&line.summary()),
                _ => {
                    if let Some(bar) = bars.remove(&host) {
                        bar.finish(&line);
                    }
                }
            }
        }
        for (host, bar) in &bars {
            if let Some(step) = report.step(host, &diagnostics.borrow()) {
                bar.step(&step);
            }
        }
        let outcome = report.outcome();
        if outcome != Outcome::Converging {
            return Ok(Some(outcome));
        }
        let superseded = folds
            .borrow()
            .declaration()
            .map(|newest| newest.offset)
            .filter(|newest| *newest > report.declaration);
        if let Some(newer) = superseded {
            tracing::info!(%newer, "a newer declaration supersedes the report's");
            bars.into_values().for_each(Bar::clear);
            eprintln!("a newer apply replaced this one; run `belmont status` to follow it");
            return Ok(Some(outcome));
        }
        let ended = || anyhow!("log connection closed");
        tokio::select! {
            changed = folds.changed() => changed.map_err(|_| ended())?,
            changed = diagnostics.changed() => {
                changed.map_err(|_| ended())?;
                let newest = diagnostics.borrow().values().map(|record| record.offset).max();
                if newest > heard {
                    heard = newest;
                    deadline = Instant::now() + QUIET;
                }
            }
            () = sleep_until(deadline) => {
                let pending = report.lines(&folds.borrow(), layout, true);
                for (host, line) in pending {
                    if let Some(bar) = bars.remove(&host) {
                        bar.finish(&line);
                    }
                }
                eprintln!(
                    "no progress for {}; hosts continue in the background; run `belmont status` \
                     to follow them",
                    layout::duration(QUIET)
                );
                return Ok(Some(Outcome::Converging));
            }
            interrupted = &mut interrupt => {
                interrupted.context("failed to listen for an interrupt")?;
                bars.into_values().for_each(Bar::clear);
                eprintln!(
                    "interrupted; hosts continue in the background; run `belmont status` to \
                     follow them"
                );
                return Ok(None);
            }
        }
    }
}

/// What a plan is read against, as its first line says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Against {
    /// Nothing: the log did not answer.
    Nothing,
    /// The newest `Declaration` the log holds, or none.
    Newest(Option<Record<Declaration>>),
}

impl Against {
    /// Returns the newest `Declaration` the log holds, when it answered and holds one.
    pub(crate) fn newest(&self) -> Option<&Record<Declaration>> {
        match self {
            Against::Nothing | Against::Newest(None) => None,
            Against::Newest(Some(newest)) => Some(newest),
        }
    }
}

/// The machines section of a plan as it is shown: the cluster, the log's host, what the plan is
/// read against, and each host's line.
#[derive(Debug)]
pub(crate) struct Machines<'a> {
    pub(crate) cluster: &'a Name,
    pub(crate) log: &'a Name,
    pub(crate) against: &'a Against,
    pub(crate) lines: Vec<Line>,
}

impl Machines<'_> {
    /// Returns the table of the section's lines, laid out for `layout`.
    pub(crate) fn table(&self, layout: &Layout) -> Table {
        layout.table(self.lines.iter().map(|line| &line.name))
    }

    /// Returns the section's heading: the cluster, and when the apply the plan is read against
    /// was made, or why every host is new.
    fn heading(&self, layout: &Layout) -> String {
        let against = match self.against {
            Against::Nothing => format!(
                " · log host `{}` did not answer within {}, so every host is new",
                self.log,
                layout::duration(log::ANSWER)
            ),
            Against::Newest(None) => String::new(),
            Against::Newest(Some(newest)) => format!(" · {}", layout.time(newest.time)),
        };
        format!("{}  {}{against}", Heading("machines"), self.cluster)
    }

    /// Returns the section's count: the mark of each host's line.
    pub(crate) fn count(&self) -> Count {
        self.lines.iter().map(|line| line.mark).collect()
    }

    /// Returns the section laid out for `layout`: its heading and each host's line.
    pub(crate) fn render(&self, layout: &Layout) -> String {
        let table = self.table(layout);
        let lines: String = self
            .lines
            .iter()
            .map(|line| table.line(line) + "\n")
            .collect();
        format!("{}\n{lines}", self.heading(layout))
    }
}

/// Returns the plans laid out for `layout`, a blank line between them: `machines`, or that no
/// cluster is declared, then `services`, the services' section laid out and its count; each
/// `None` when its section failed. Their totals in words close them.
pub(crate) fn plans(
    machines: Option<Option<&Machines<'_>>>,
    services: Option<(String, Count)>,
    layout: &Layout,
) -> String {
    let hosts = machines.flatten().map(Machines::count).unwrap_or_default();
    let machines = machines.map(|machines| match machines {
        Some(machines) => machines.render(layout),
        None => format!("{}  no cluster in {CLUSTERS}/\n", Heading("machines")),
    });
    let (services, resources) = services.unzip();
    let sections: Vec<String> = [machines, services]
        .into_iter()
        .flatten()
        .filter(|section| !section.is_empty())
        .collect();
    let resources = resources.unwrap_or_default();
    let totals = layout.totals(hosts.words("host").chain(resources.words("resource")));
    format!("{}\n{totals}\n", sections.join("\n"))
}

/// Returns `questions`, each a line marked as asked, after a blank line, as `plan` prints what
/// `apply` would ask, laid out for `layout`; nothing when there is none.
pub(crate) fn questions(questions: &[String], layout: &Layout) -> String {
    if questions.is_empty() {
        return String::new();
    }
    let table = layout.table([]);
    let lines = questions.iter().map(|question| {
        let line = Line::new(Mark::Ask, layout::Name::default()).with(Detail::text(question));
        table.line(&line) + "\n"
    });
    std::iter::once(String::from("\n")).chain(lines).collect()
}

#[cfg(test)]
mod tests {
    use protocol::{Deploy, Deploys, Status, Statuses};

    use super::*;
    use crate::apply::tests::{
        A, B, PROCESS, declaration, deploy, id, name, plain, record, status, system,
    };

    /// A report of declaration 10, waiting for `a` and `b` at version 2 while each runs version 1
    /// since 09:00, its lines printed as `apply` prints them to a pipe, and the folds of a recorded
    /// log.
    struct Recorded {
        declaration: Record<Declaration>,
        report: Report,
        table: Table,
        deploys: Deploys,
        statuses: Statuses,
        diagnostics: Diagnostics,
        printed: Vec<String>,
    }

    impl Recorded {
        fn new() -> Recorded {
            let mut statuses = Statuses::default();
            statuses.insert(status(2, A, 1, Ok(())));
            statuses.insert(status(3, B, 1, Ok(())));
            let hosts =
                [("a", A), ("b", B)].map(|(host, text)| (name(host), id(text), Some(id(A))));
            Recorded {
                declaration: record(10, PROCESS, declaration(&[("a", 2), ("b", 2)])),
                report: Report::new(Offset::from(10), hosts.into_iter()),
                table: Layout::default().table([&"a".into(), &"b".into()]),
                deploys: Deploys::default(),
                statuses,
                diagnostics: Diagnostics::new(),
                printed: Vec::new(),
            }
        }

        /// Returns the folds of the recorded log.
        fn folds(&self) -> Folds {
            Folds::new(
                watch::channel(Some(self.declaration.clone())).1,
                watch::channel(self.deploys.clone()).1,
                watch::channel(self.statuses.clone()).1,
            )
        }

        /// Folds `deploys` and `statuses` in, and prints the line of each host whose progress
        /// changed.
        fn fold(&mut self, deploys: Vec<Record<Deploy>>, statuses: Vec<Record<Status>>) {
            for deploy in deploys {
                self.deploys.insert(deploy);
            }
            for status in statuses {
                self.statuses.insert(status);
            }
            let folds = self.folds();
            let lines = self
                .report
                .lines(&folds.borrow(), &Layout::default(), false);
            for (_, line) in lines {
                self.printed.push(plain(&self.table.line(&line)));
            }
        }
    }

    /// The detail line of a host running version 1 since 09:00, on a pipe.
    const SINCE: &str = "       26.11 (11111111) since 2026-11-18T09:00:00Z";

    // A recorded log: a deploy of the declaration before is no build of this one; `a` builds and
    // runs its system; `b`'s build fails, with every line of its error; the report fails.
    #[test]
    fn a_failed_build_fails_the_report() {
        let mut recorded = Recorded::new();
        recorded.fold(vec![deploy(4, A, 1, Ok(1))], vec![]);
        assert!(recorded.printed.is_empty(), "{:?}", recorded.printed);
        recorded.fold(vec![deploy(11, A, 10, Ok(2))], vec![]);
        recorded.fold(
            vec![deploy(12, B, 10, Err("error: builder failed\nexit code 1"))],
            vec![status(13, A, 2, Ok(()))],
        );
        assert_eq!(
            recorded.printed,
            [
                format!("  … a  switching\n{SINCE}"),
                String::from("  ✓ a  26.11 (22222222) since 2026-11-18T09:00:00Z"),
                format!("  ✗ b  build: error: builder failed\n       exit code 1\n{SINCE}"),
            ]
        );
        assert_eq!(recorded.report.outcome(), Outcome::Failed);
    }

    // A recorded log: both build; `a` runs its system, and `b`'s switch fails and is reported
    // once; a failed switch from before the declaration is no failure of this one.
    #[test]
    fn a_failed_switch_fails_the_report() {
        let mut recorded = Recorded::new();
        recorded.fold(vec![], vec![status(5, B, 2, Err("an old failure"))]);
        assert!(recorded.printed.is_empty(), "{:?}", recorded.printed);
        recorded.fold(
            vec![deploy(11, A, 10, Ok(2)), deploy(12, B, 10, Ok(2))],
            vec![status(13, A, 2, Ok(()))],
        );
        recorded.fold(
            vec![],
            vec![status(14, B, 2, Err("switch-to-configuration failed"))],
        );
        recorded.fold(
            vec![],
            vec![status(15, B, 2, Err("switch-to-configuration failed"))],
        );
        assert_eq!(
            recorded.printed,
            [
                String::from("  ✓ a  26.11 (22222222) since 2026-11-18T09:00:00Z"),
                format!("  … b  switching\n{SINCE}"),
                format!("  ✗ b  switch: switch-to-configuration failed\n{SINCE}"),
            ]
        );
        assert_eq!(recorded.report.outcome(), Outcome::Failed);
    }

    // A recorded log: `a` converges and `b` never answers after its build; once the bound passes
    // with nothing heard, `b`'s line is printed as it stands, and the exit is a success. Every
    // host running is a success too.
    #[test]
    fn a_host_that_never_answers_is_pending() {
        let mut recorded = Recorded::new();
        recorded.fold(
            vec![deploy(11, A, 10, Ok(2)), deploy(12, B, 10, Ok(2))],
            vec![status(13, A, 2, Ok(()))],
        );
        assert_eq!(recorded.report.outcome(), Outcome::Converging);
        let folds = recorded.folds();
        let pending = recorded
            .report
            .lines(&folds.borrow(), &Layout::default(), true);
        assert_eq!(
            pending
                .iter()
                .map(|(_, line)| plain(&recorded.table.line(line)))
                .collect::<Vec<_>>(),
            [format!("  … b  switching\n{SINCE}")]
        );
        recorded.fold(vec![], vec![status(14, B, 2, Ok(()))]);
        assert_eq!(recorded.report.outcome(), Outcome::Converged);
    }

    /// The diagnostic `message` of `author` at `offset`.
    fn diagnostic(offset: u64, author: &str, message: &str) -> Record<Diagnostic> {
        let diagnostic = Diagnostic {
            unit: "belmont.service".into(),
            priority: protocol::Priority::Informational,
            time: "2026-11-18T09:00:00Z".parse().expect("a time"),
            message: message.into(),
        };
        record(offset, author, diagnostic)
    }

    // A host's step is the first line of the newest diagnostic of its builder while it builds,
    // and of its own once built, each store path named by its name.
    #[test]
    fn a_hosts_step_is_its_newest_diagnostic() {
        let mut recorded = Recorded::new();
        for (offset, author, message) in [
            (
                11,
                A,
                "building '/nix/store/7ivs6pay5p8878wmv7m9y1qxlap9jxxx-belmont-0.64.0.drv'",
            ),
            (12, B, "switching\nto a"),
        ] {
            let record = diagnostic(offset, author, message);
            recorded.diagnostics.insert(record.author, record);
        }
        let step = |recorded: &Recorded| recorded.report.step(&name("b"), &recorded.diagnostics);
        assert_eq!(
            step(&recorded).as_deref(),
            Some("building 'belmont-0.64.0'")
        );
        recorded.fold(vec![deploy(13, B, 10, Ok(2))], vec![]);
        assert_eq!(step(&recorded).as_deref(), Some("switching"));
    }

    // The diagnostic fold notifies on every record of the topic, and holds only those of the
    // hosts the report waits for and their builders: a cluster that keeps logging elsewhere
    // leaves the report pending once the bound passes, and a diagnostic the fold holds is heard.
    #[tokio::test(start_paused = true)]
    async fn a_diagnostic_from_another_host_is_not_heard() {
        let recorded = Recorded::new();
        let (_declarations, declarations) = watch::channel(Some(recorded.declaration.clone()));
        let (_deploys, deploys) = watch::channel(recorded.deploys.clone());
        let (_statuses, statuses) = watch::channel(recorded.statuses.clone());
        let (logged, diagnostics) = watch::channel(Diagnostics::new());
        let followed = Followed {
            folds: Folds::new(declarations, deploys, statuses),
            diagnostics,
        };
        let started = Instant::now();
        let logging = tokio::spawn(async move {
            tokio::time::sleep(QUIET / 2).await;
            logged.send_modify(|held| {
                let heard = diagnostic(11, A, "building");
                held.insert(heard.author, heard);
            });
            loop {
                tokio::time::sleep(QUIET / 2).await;
                logged.send_modify(|_| {});
            }
        });
        let mut report = recorded.report;
        let layout = Layout::default();
        let live = Live::new(&layout);
        let followed = follow(
            &mut report,
            &live,
            recorded.table,
            &layout,
            followed,
            std::future::pending(),
        );
        let outcome = tokio::time::timeout(QUIET * 4, followed).await;
        logging.abort();
        assert_eq!(
            outcome.expect("the bound ends it").expect("an outcome"),
            Some(Outcome::Converging)
        );
        assert_eq!(started.elapsed(), QUIET / 2 + QUIET);
    }

    // A host's line in a plan: a guest this Mac creates is a new guest, a host whose changes read
    // lists them before its hash, and any other names its system; a credential `apply` rewrites
    // changes the host, and one unchecked says why.
    #[test]
    fn a_planned_line_says_what_the_plan_does() {
        let shown = |line: Line| plain(&Layout::default().table([&line.name]).line(&line));
        let system = system("b", 2);
        let b = name("b");
        assert_eq!(
            shown(planned(&b, Change::New, &system, true, None, None)),
            "  + b  new guest (22222222)"
        );
        let changes = [String::from("module modules/zsh changed")];
        let changed = |credential| {
            planned(
                &b,
                Change::Changes,
                &system,
                false,
                Some(&changes),
                credential,
            )
        };
        assert_eq!(
            shown(changed(None)),
            "  ~ b  module modules/zsh changed (22222222)"
        );
        assert_eq!(
            shown(planned(
                &b,
                Change::Unchanged,
                &system,
                false,
                None,
                Some(&Held::Same)
            )),
            "  = b  26.11 (22222222)"
        );
        let differs = planned(
            &b,
            Change::Unchanged,
            &system,
            false,
            None,
            Some(&Held::Differs),
        );
        assert_eq!(shown(differs), "  ~ b  26.11 (22222222)\n       credential");
        assert_eq!(
            shown(changed(Some(&Held::Differs))),
            "  ~ b  module modules/zsh changed (22222222)\n       credential"
        );
        let unreached = Held::Unreached(String::from("no route"));
        let unreached = planned(
            &b,
            Change::Unchanged,
            &system,
            false,
            None,
            Some(&unreached),
        );
        assert_eq!(
            shown(unreached),
            "  = b  26.11 (22222222)\n       credential unchecked: no route"
        );
    }
}
