//! [`run`]: `locket status`, one line per host the newest `Declaration` names, in columns: a
//! margin that marks this machine, the host's [`Mark`], its name, the kind of its machine, its
//! roles, and its state. A host that runs the declared system shows the age of its `Status`; one
//! on its way shows a [`changing`] bar of the four [`Stage`]s at the stage and counts its
//! `Progress` reports; one that failed shows the bar stopped at the failed stage and its error;
//! one that never reported shows why. `--long` adds the system and the description under each
//! host, and `--watch` redraws the table as records arrive.
//!
//! ```text
//!   ✓ laptop   existing       store, builder   2h
//! > ✓ dev      hypervisor     builder          4m
//!   ◐ mail     google-cloud                    ━━━━ ━━━━ ──── ────  switch
//!   ✗ web      google-cloud                    ━━━━ ━━━━ ━━━━ ────  error: activation failed
//!   ○ new      google-cloud                    not created
//! ```

use std::io::Write as _;
use std::time::Duration;

use anstyle::Style;
use anyhow::{Context as _, Result, anyhow};
use control::fold::Ref;
use control::{Counts, Failure, Folds, Phase, Progresses, Stage};
use declaration::Locket;
use identity::{EndpointId, Host, Id, Name};
use jiff::Timestamp;

use crate::evaluate::EXISTING;
use crate::plan::version;
use crate::reach::Reach;
use crate::render::{self, Block, Layout, Live, Mark, Row, bar, changing};

/// How often `--watch` redraws the ages when no record arrives.
const REFRESH: Duration = Duration::from_secs(30);

/// How `status` shows its table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shown {
    /// Adds each host's system and description beneath it.
    pub long: bool,
    /// Redraws the table as records arrive, until interrupted.
    pub watch: bool,
}

/// Returns the row of the host `name`, whose id is `id`, from `folds` and `progresses`, with
/// what `locket`'s file declares of it; `here` marks this machine, and `long` adds its system and
/// description beneath it.
fn row(
    (name, id, here): (&Name, Id<Host>, bool),
    locket: Option<&Locket>,
    folds: &Ref<'_>,
    progresses: &Progresses,
    (now, long): (Timestamp, bool),
) -> Row {
    let running = folds.running(id);
    let record = folds.progress(progresses, id);
    let reported = |least: Stage| match record.map(|record| &record.payload) {
        Some(progress) if progress.stage >= least => (progress.stage, progress.counts),
        _ => (least, None),
    };
    let host = locket.and_then(|locket| locket.host(name).ok());
    let kind = host.map(|host| {
        let machine = host.machine();
        machine.map_or(EXISTING, |machine| machine.kind.as_str())
    });
    let (mark, state) = match folds.phase(id) {
        Some(Phase::Running) => {
            let since = running.map(|record| render::age(record.time, now));
            (Mark::Done, since.unwrap_or_default())
        }
        Some(Phase::Built) => {
            let (stage, counts) = reported(Stage::Fetch);
            (Mark::Changing, changing(stage, counts))
        }
        Some(Phase::Failed(failure)) => {
            let (failed, cause) = match &failure {
                Failure::Build(cause) => (Stage::Build, cause),
                Failure::Switch(cause) => (Stage::Switch, cause),
            };
            // A switch fails at the stage the host reported; a build at the one its builder did.
            let stopped = record.filter(|record| {
                matches!(failure, Failure::Build(_)) || record.author == EndpointId::from(id)
            });
            let (stage, counts) = stopped.map_or((failed, None), |record| {
                (record.payload.stage, record.payload.counts)
            });
            let fraction = counts.as_ref().and_then(Counts::fraction);
            let cause = cause.lines().next().unwrap_or_default();
            let bar = bar(stage, fraction, true);
            (Mark::Failed, format!("{bar}  error: {cause}"))
        }
        Some(Phase::Pending | Phase::Building) if running.is_some() => {
            let (stage, counts) = reported(Stage::Build);
            (Mark::Changing, changing(stage, counts))
        }
        Some(Phase::Pending | Phase::Building) => {
            let state = match kind {
                Some(kind) if kind != EXISTING => "not created",
                _ => "not reported",
            };
            (Mark::Absent, String::from(state))
        }
        None => (Mark::Absent, String::from("no system declared")),
    };
    let newest = folds.declaration().map(|newest| &newest.payload);
    let target = newest.and_then(|newest| newest.build(id).map(control::Build::system));
    let system = running
        .map(|record| record.payload.system.clone())
        .or(target);
    let system = system.map(|system| version(name, &system));
    let description = host
        .and_then(declaration::Host::description)
        .map(str::to_owned);
    let shown: Vec<String> = system.into_iter().chain(description).collect();
    let mut roles = Vec::new();
    if let Some(topology) = newest.map(control::Declaration::topology) {
        if topology.stores(id) {
            roles.push("store");
        }
        if topology.builders().any(|unit| unit.host == id) {
            roles.push("builder");
        }
    }
    let dim = Style::new().dimmed();
    let long = (long && !shown.is_empty()).then(|| format!("{dim}{}{dim:#}", shown.join(" · ")));
    Row {
        here,
        mark,
        cells: [
            name.to_string(),
            kind.unwrap_or_default().to_owned(),
            roles.join(", "),
        ],
        state,
        beneath: long.into_iter().collect(),
    }
}

/// Returns the table of the hosts of the newest `Declaration` in `folds`, with `progresses`;
/// `locket` is the locket's file where `status` runs among it, and `nodename` this machine's
/// host name.
pub(crate) fn table(
    folds: &Ref<'_>,
    progresses: &Progresses,
    locket: Option<&Locket>,
    nodename: &str,
    shown: (Timestamp, bool),
) -> Vec<String> {
    let Some(newest) = folds.declaration() else {
        return Vec::new();
    };
    let topology = newest.payload.topology();
    let rows: Vec<Row> = (topology.hosts().iter())
        .map(|(name, &id)| {
            let host = (name, id, name.as_str() == nodename);
            row(host, locket, folds, progresses, shown)
        })
        .collect();
    render::rows(&rows)
}

/// Returns this machine's host name, which marks its row.
fn nodename() -> String {
    let uname = rustix::system::uname();
    let nodename = uname.nodename().to_string_lossy();
    let short = nodename.split('.').next().unwrap_or_default();
    short.to_owned()
}

/// Folds the log `reach` reaches and prints the table of the hosts the newest `Declaration`
/// names, once, or with [`Shown::watch`] redrawn as records arrive until interrupted. Where each
/// runs and its description come from `locket`, the locket's file, when `status` runs among it.
///
/// # Errors
///
/// The log failing to fold, standard output failing to write, and the interrupt failing to be
/// listened for.
pub async fn run(reach: &Reach, locket: Option<&Locket>, shown: Shown) -> Result<()> {
    let nodename = nodename();
    let log = reach.log();
    let mut folds = Folds::fold(log).await.context("failed to fold the log")?;
    let mut progresses = log
        .fold(Progresses::insert)
        .await
        .context("failed to fold the log")?;
    let lines = |folds: &Folds, progresses: &Progresses| {
        let at = (Timestamp::now(), shown.long);
        table(&folds.borrow(), progresses, locket, &nodename, at)
    };
    if !shown.watch {
        let lines = lines(&folds, &progresses.borrow());
        let text: String = lines.iter().map(|line| line.clone() + "\n").collect();
        let mut stdout = anstream::stdout().lock();
        return stdout.write_all(text.as_bytes()).map_err(render::output);
    }
    let mut block = Block::new(Live::new(&Layout::stdout()));
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    loop {
        let progressed = progresses.borrow_and_update().clone();
        block.show(lines(&folds, &progressed));
        tokio::select! {
            changed = folds.changed() => changed.map_err(|_| anyhow!("log connection closed"))?,
            changed = progresses.changed() => {
                changed.map_err(|_| anyhow!("log connection closed"))?;
            }
            () = tokio::time::sleep(REFRESH) => {}
            interrupted = &mut interrupt => {
                interrupted.context("failed to listen for an interrupt")?;
                block.finish();
                return Ok(());
            }
        }
    }
}
