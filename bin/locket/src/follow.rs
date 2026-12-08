//! Following a published declaration until every host runs it: `locket:run@1` and
//! `locket:switch@1` watched, and each host's kernel asked what it runs.

use std::collections::BTreeMap;
use std::io::Write;
use std::pin::Pin;
use std::time::Duration;

use anyhow::{Result, bail};
use futures::future::join_all;
use futures::stream::{self, Stream, StreamExt as _};
use locket::declaration::{Declaration, Source};
use locket::kernel::Status;
use locket::nix::{Run, Switch};
use locket::{Event, Record};

use crate::operator::{self, Operator};
use crate::render::{self, Line, Mark, Observed};

/// How often each host's kernel is asked what it runs.
const POLL: Duration = Duration::from_secs(2);

/// How long a watch that failed waits before it is sent again.
const RETRY: Duration = Duration::from_secs(1);

/// The most events one watch returns.
const LIMIT: u32 = 64;

/// What one watch or one round of asking observed.
enum Update {
    /// Events of `locket:run@1`.
    Runs(Vec<Record<Run>>),
    /// Events of `locket:switch@1`.
    Switches(Vec<Record<Switch>>),
    /// What each host's kernel answered.
    Statuses(BTreeMap<String, Option<Status>>),
    /// Nothing: a watch failed.
    Nothing,
}

/// The updates of one source.
type Updates<'a> = Pin<Box<dyn Stream<Item = Update> + 'a>>;

/// Follows `declaration`, published at the offset `published`, until every host runs its system
/// and its components, writing each host's progress to `out` as it changes.
///
/// # Errors
///
/// Returns the reason where a build fails or a switch reverts, and an error where `out` does
/// not write.
pub(crate) async fn follow<O: Operator>(
    operator: &O,
    declaration: &Declaration,
    published: u64,
    out: &mut impl Write,
) -> Result<()> {
    let mut observed = Observed::default();
    for path in derivations(declaration) {
        if let Ok(Some(Record {
            value: Some(run), ..
        })) = operator.get::<Run>(&path).await
        {
            observed.runs.insert(path, run.state);
        }
    }
    for host in declaration.hosts.keys() {
        if let Ok(Some(Record {
            value: Some(switch),
            ..
        })) = operator.get::<Switch>(host).await
        {
            observed.switches.insert(host.clone(), switch);
        }
    }
    let hosts = declaration.hosts.keys().cloned().collect();
    let mut updates = stream::select_all([
        watched(operator, published, Update::Runs),
        watched(operator, published, Update::Switches),
        statuses(operator, hosts),
    ]);
    let mut shown: BTreeMap<String, Line> = BTreeMap::new();
    loop {
        let progress = render::progress(declaration, published, &observed);
        if let Some((_, failed)) = progress.iter().find(|(_, line)| line.mark == Mark::Failed) {
            bail!("{}", failed.text);
        }
        for (host, line) in &progress {
            if shown.get(host) != Some(line) {
                writeln!(out, "{line}")?;
            }
        }
        if progress.iter().all(|(_, line)| line.mark == Mark::Done) {
            return Ok(());
        }
        shown = progress.into_iter().collect();
        match updates.next().await {
            Some(update) => apply(&mut observed, update),
            None => bail!("the watches ended"),
        }
    }
}

/// Returns the store path of each derivation `declaration` states.
fn derivations(declaration: &Declaration) -> Vec<String> {
    let systems = declaration.hosts.values().filter_map(|host| host.system.as_ref());
    let components = declaration
        .components
        .values()
        .filter_map(|component| match &component.source {
            Source::Derivation(derivation) => Some(derivation),
            Source::Blob(_) => None,
        });
    systems.chain(components).map(|derivation| derivation.path.clone()).collect()
}

/// Records `update` in `observed`.
fn apply(observed: &mut Observed, update: Update) {
    match update {
        Update::Runs(records) => {
            for record in records {
                match record.value {
                    Some(run) => observed.runs.insert(record.key, run.state),
                    None => observed.runs.remove(&record.key),
                };
            }
        }
        Update::Switches(records) => {
            for record in records {
                match record.value {
                    Some(switch) => observed.switches.insert(record.key, switch),
                    None => observed.switches.remove(&record.key),
                };
            }
        }
        Update::Statuses(statuses) => observed.statuses.extend(statuses),
        Update::Nothing => {}
    }
}

/// Returns the events of `E`'s topic after the offset `after`, as they are published.
fn watched<'a, E: Event + 'a, O: Operator>(
    operator: &'a O,
    after: u64,
    update: fn(Vec<Record<E>>) -> Update,
) -> Updates<'a> {
    Box::pin(stream::unfold(after, move |after| async move {
        match operator.watch::<E>(Some(after), LIMIT).await {
            Ok(records) => {
                let next = records.last().map_or(after, |record| record.offset);
                Some((update(records), next))
            }
            Err(_) => {
                tokio::time::sleep(RETRY).await;
                Some((Update::Nothing, after))
            }
        }
    }))
}

/// Returns what each of `hosts` runs, asked at once and then every [`POLL`].
fn statuses<'a, O: Operator>(operator: &'a O, hosts: Vec<String>) -> Updates<'a> {
    Box::pin(stream::unfold((hosts, true), move |(hosts, first)| async move {
        if !first {
            tokio::time::sleep(POLL).await;
        }
        let asked = hosts
            .iter()
            .map(|host| async move { (host.clone(), operator::status(operator, host).await) });
        let statuses = join_all(asked).await.into_iter().collect();
        Some((Update::Statuses(statuses), (hosts, false)))
    }))
}
