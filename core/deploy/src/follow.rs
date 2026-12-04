//! [`follow`]: the hosts a `Declaration` names followed until each runs its system or fails, and
//! [`line`], how one host stands, as `deploy` and `status` print it.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, anyhow};
use control::fold::Ref;
use control::job::Building;
use control::{Diagnostic, Outcome, Phase, Progresses};
use identity::{EndpointId, Host, Id, Name};
use log::{Offset, Record};
use tokio::time::Instant;

use crate::machines::Changed;
use crate::plan::version;
use crate::publish::Published;
use crate::reach::Reach;
use crate::render::{self, Bar, Count, Detail, Layout, Line, Live, Mark};
use crate::{Exit, QUIET};

/// The newest `Diagnostic` of each host, by its endpoint.
pub type Diagnostics = BTreeMap<EndpointId, Record<Diagnostic>>;

/// How the followed hosts ended: the run's exit, and the mark of each host's last line.
#[derive(Debug)]
pub struct Followed {
    /// The run's exit: converged, failed, unfinished or interrupted.
    pub exit: Exit,
    /// The mark of each host's last line.
    pub marks: Count,
}

impl From<&Phase> for Mark {
    fn from(phase: &Phase) -> Mark {
        match phase {
            Phase::Pending | Phase::Building | Phase::Built => Mark::Working,
            Phase::Running => Mark::Done,
            Phase::Failed(_) => Mark::Failed,
        }
    }
}

/// Returns the line of `host`, named `name`, from `folds`: its way toward the system the newest
/// `Declaration` names for it, building, switching, running, or failed with its error, or that
/// none is declared; then the system its newest successful `Status` runs, since that record's
/// time as `layout` shows it.
#[must_use]
pub fn line(name: &Name, host: Id<Host>, folds: &Ref<'_>, layout: &Layout) -> Line {
    let line = match folds.phase(host) {
        Some(phase) => {
            let line = Line::new((&phase).into(), name.as_str().into());
            match phase {
                Phase::Pending | Phase::Building => line.with(Detail::text("building")),
                Phase::Built => line.with(Detail::text("switching")),
                Phase::Running => line,
                Phase::Failed(failure) => line.with(Detail::Text(failure.to_string())),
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

/// What `deploy` waits for once it has appended: the declaration's offset, and each host with its
/// id and the phase last shown.
#[derive(Debug)]
pub(crate) struct Report {
    declaration: Offset,
    hosts: BTreeMap<Name, (Id<Host>, Phase)>,
}

impl Report {
    /// Returns the report of the declaration at `declaration` over `hosts`, each pending.
    pub(crate) fn new(declaration: Offset, hosts: &BTreeMap<Name, Id<Host>>) -> Report {
        let hosts = hosts
            .iter()
            .map(|(name, id)| (name.clone(), (*id, Phase::Pending)));
        Report {
            declaration,
            hosts: hosts.collect(),
        }
    }

    /// Applies `folds`: returns the [`line`] of each host whose phase changed, or under
    /// `pending` of each still on its way, and how the hosts stand once each has ended. Nothing
    /// applies until the report's declaration is the newest the folds hold.
    pub(crate) fn apply(
        &mut self,
        folds: &Ref<'_>,
        layout: &Layout,
        pending: bool,
    ) -> (Vec<(Name, Line)>, Option<Outcome>) {
        let mut lines = Vec::new();
        if folds.declaration().map(|newest| newest.offset) == Some(self.declaration) {
            for (host, (id, shown)) in &mut self.hosts {
                let phase = folds.phase(*id).filter(|_| !shown.is_final());
                if let Some(phase) = phase.filter(|phase| pending || phase != shown) {
                    lines.push((host.clone(), line(host, *id, folds, layout)));
                    *shown = phase;
                }
            }
        }
        let outcome: Outcome = self.hosts.values().map(|(_, phase)| phase).collect();
        (lines, (outcome != Outcome::Converging).then_some(outcome))
    }

    /// Returns the hosts still on their way.
    fn pending(&self) -> impl Iterator<Item = &Name> {
        let hosts = self.hosts.iter();
        hosts
            .filter(|(_, (_, phase))| !phase.is_final())
            .map(|(name, _)| name)
    }

    /// Returns the mark of each host's phase.
    fn marks(&self) -> Count {
        self.hosts.values().map(|(_, phase)| phase.into()).collect()
    }
}

/// Returns what `host` is doing, from `folds` and `diagnostics`: while a builder runs its build,
/// the newest line of the build's log, and otherwise the first line of the host's newest
/// diagnostic; each store path named by its name alone.
fn step(host: Id<Host>, folds: &Ref<'_>, diagnostics: &Diagnostics) -> Option<String> {
    let line = match folds.build(host) {
        Some(Building::Running {
            line: Some(line), ..
        }) => line,
        _ => {
            let newest = diagnostics.get(&EndpointId::from(host))?;
            newest.payload.message.lines().next()?
        }
    };
    Some(line.split(' ').map(stored).collect::<Vec<_>>().join(" "))
}

/// Returns `word` with a store path in it named by its name alone, without the store's
/// directory, the digest and a derivation's `.drv`: `'/nix/store/<digest>-locket-0.64.0.drv'`
/// as `'locket-0.64.0'`.
pub(crate) fn stored(word: &str) -> String {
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

/// Follows the hosts `published` waits for, each a live line showing its phase and its step,
/// until every one runs its system or fails, a newer `Declaration` replaces it, [`QUIET`] passes
/// with nothing heard, or `interrupt` comes; each line settles into its host's [`line`]. Once
/// [`QUIET`] passes, the tail of the console of each host still on its way whose machine the run
/// `changed` is printed.
///
/// # Errors
///
/// The log refusing the folds of `progress` and `diagnostic`, and the log's connection closing.
pub async fn follow<I>(
    reach: &Reach,
    published: &Published,
    changed: &Changed<'_>,
    layout: &Layout,
    interrupt: impl Future<Output = I>,
) -> Result<Followed> {
    let after = reach.log().after(published.offset);
    let diagnostics = after.fold(|newest: &mut Diagnostics, record: Record<Diagnostic>| {
        newest.insert(record.author, record);
    });
    let progresses = after.fold(Progresses::insert);
    let (mut diagnostics, mut progresses) =
        tokio::try_join!(diagnostics, progresses).context("failed to follow the hosts")?;
    let mut folds = published.folds.clone();
    let mut report = Report::new(published.offset, &published.awaited);
    let mut shown = Vec::new();
    let live = Live::new(layout);
    let names: Vec<render::Name> = (published.awaited.keys())
        .map(|name| name.as_str().into())
        .collect();
    let table = layout.table(&names);
    let mut bars: BTreeMap<Name, Bar> = (published.awaited.keys())
        .map(|host| {
            (
                host.clone(),
                live.bar(table, &host.as_str().into(), "building"),
            )
        })
        .collect();
    let settle = |bars: &mut BTreeMap<Name, Bar>, lines: Vec<(Name, Line)>| {
        for (host, line) in lines {
            match (line.mark, bars.get_mut(&host)) {
                (Mark::Working, Some(bar)) => bar.phase(&line.summary()),
                _ => bars
                    .remove(&host)
                    .into_iter()
                    .for_each(|bar| bar.finish(&line)),
            }
        }
    };
    tokio::pin!(interrupt);
    let mut deadline = Instant::now() + QUIET;
    loop {
        let (lines, outcome) = report.apply(&folds.borrow(), live.layout(), false);
        if !lines.is_empty() {
            deadline = Instant::now() + QUIET;
        }
        settle(&mut bars, lines);
        let showing: Vec<_> = (bars.iter_mut())
            .map(|(host, bar)| {
                let id = published.awaited[host];
                let (phase, step) = {
                    let borrowed = folds.borrow();
                    let progress = borrowed.progress(&progresses.borrow(), id);
                    let phase =
                        progress.map(|progress| render::changing(progress.stage, progress.counts));
                    (phase, step(id, &borrowed, &diagnostics.borrow()))
                };
                if let Some(phase) = &phase {
                    bar.phase(phase);
                }
                if let Some(step) = &step {
                    bar.step(step);
                }
                (phase, step)
            })
            .collect();
        // A build's progress arrives in its run, in the folds: a change of what a bar shows is
        // progress heard.
        if showing != shown {
            deadline = Instant::now() + QUIET;
            shown = showing;
        }
        if let Some(outcome) = outcome {
            return Ok(Followed {
                exit: outcome.into(),
                marks: report.marks(),
            });
        }
        let newest = folds.borrow().declaration().map(|newest| newest.offset);
        if newest.is_some_and(|newest| newest > published.offset) {
            drop(bars);
            eprintln!("a newer deploy replaced this one");
            render::advise("run `locket status` to follow it");
            return Ok(Followed {
                exit: Exit::Unfinished,
                marks: report.marks(),
            });
        }
        tokio::select! {
            biased;
            _ = &mut interrupt => {
                drop(bars);
                eprintln!(
                    "interrupted; hosts continue in the background; run `locket status` to \
                     follow them"
                );
                return Ok(Followed {
                    exit: Exit::Interrupted,
                    marks: report.marks(),
                });
            }
            changed = folds.changed() => changed.map_err(|_| anyhow!("log connection closed"))?,
            changed = progresses.changed() => {
                changed.map_err(|_| anyhow!("log connection closed"))?;
                deadline = Instant::now() + QUIET;
            }
            changed = diagnostics.changed() => {
                changed.map_err(|_| anyhow!("log connection closed"))?;
                deadline = Instant::now() + QUIET;
            }
            () = tokio::time::sleep_until(deadline) => {
                let (pending, _) = report.apply(&folds.borrow(), live.layout(), true);
                settle(&mut bars, pending);
                drop(bars);
                changed.print_consoles(report.pending()).await;
                eprintln!(
                    "no progress for {}; hosts continue in the background; run `locket status` \
                     to follow them",
                    render::duration(QUIET)
                );
                return Ok(Followed {
                    exit: Exit::Unfinished,
                    marks: report.marks(),
                });
            }
        }
    }
}
