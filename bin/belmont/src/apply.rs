//! `belmont plan` and `belmont apply`: two independent sections, the machines and the services,
//! each planned and printed; `apply` then asks each section's questions and publishes it. A
//! failure of one section is reported and the other runs on, and the exit status says whether
//! either failed.
//!
//! The services section ([`Services`]) needs the root seed and `services/` alone: it plans what
//! each account holds against its declaration, and once its questions are answered makes the
//! changes, before the machines' are published.
//!
//! The machines section is three steps, each a type consumed to make the next, so publishing an
//! unasked plan cannot be written.
//!
//! - [`Context::new`] → [`Plan`] and [`Context`]: what was decided, and what acting on it
//!   takes; nothing changed. It opens the declaration, with the cluster's flake locked and its
//!   `belmont` locked to this belmont; evaluates the system of every NixOS host to its
//!   derivation and adds the closure of each derivation the newest `Declaration` does not name to
//!   a store in memory, and on a Mac the system of the darwin host the Mac is ([`Mac::find`]). The
//!   plan prints one line per host against the
//!   newest `Declaration` the log holds, each guest of the Mac whose disk is absent as new, and
//!   the Mac's against the system it runs. `plan` ends there.
//! - [`Plan::ask`] → [`Answers`]: whether the Mac is the one darwin host its name does not name;
//!   a declined or unasked question leaves the machines as they are. An `Answers` owns the plan
//!   it answers, and [`Plan::ask`] alone makes one.
//! - [`Answers::publish`], through the [`Context`]: the effects. It makes the Mac its host
//!   ([`Mac::switch`]), brings up each absent guest ([`bootstrap::guests`]), and reads the log
//!   again when it did not answer the plan, as on a first run, whose log lives in a guest yet to
//!   exist. Then it serves the closures and appends a `Declaration` conditional on the one the
//!   plan read; an error before the append leaves the log as it was. Then it waits until an
//!   object host holds every closure the record names, and follows the `deploy`, `status` and
//!   `diagnostic` topics, each host a [`Bar`] of its [`Progress`] and its newest diagnostic, until
//!   every host it waits for runs its system or has failed, or until nothing has been heard for
//!   [`QUIET`]. A failed build's line holds nix's error from its `Deploy`, the failed derivations
//!   and the lines that carry why, then the last lines its builder forwarded before the `Deploy`.
//!   It waits for each host the plan names changed or new, and each unchanged host that runs
//!   another system than its own as the plan is read; a diagnostic from one of them or from its
//!   builder is heard.
//!
//! Standard output holds each section's heading, one [`Line`] per host, resource and event,
//! the plan's totals in words, the [`Live`] lines of work in progress, and under `apply` one line
//! of what the run did; standard error holds what the run does between them. A host's plan line
//! says what changes ([`SystemConfiguration::changes`]) and its system's short hash.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anstream::{eprintln, print, println};
use anyhow::{Context as _, Result, anyhow, bail};
use declaration::CLUSTERS;
use futures_util::future::{join_all, select_ok, try_join_all};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use identity::{EndpointId, Host, Id, Name, Root, Seed};
use iroh::protocol::Router;
use iroh_blobs::api::TempTag;
use log::{Log, Offset, Record};
use nix::{Daemon, Derivation, FlakeRef, System};
use object::Store;
use protocol::{
    Build, Change, Closure, Declaration, Declarations, Deploy, Deploys, Diagnostic, Failure,
    Outcome, Progress, Statuses,
};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use build::SystemConfiguration;

use crate::bootstrap::{self, Seeding};
use crate::cluster::{Cluster, warn_skipped};
use crate::darwin::{self, Mac};
use crate::layout::{self, Count, Detail, Heading, Layout, Line, Mark, Table};
use crate::live::{Bar, Live};
use crate::locked;
use crate::settings::{self, Settings};

mod answers;
mod services;

use answers::Answers;
use services::Services;

/// How long an object host has to take the closures a `Declaration` names.
const HOLD: Duration = Duration::from_secs(300);

/// How long `apply` follows the cluster with nothing heard before it ends: longer than a host
/// takes to fall back from a system that fails at boot, three boots of it and one of the system
/// before.
const QUIET: Duration = Duration::from_mins(10);

/// How many of a failed build's last lines `apply` prints, as many as nix prints.
const LOG_LINES: usize = 25;

/// The diagnostics `apply` has heard since its declaration, by author.
type Diagnostics = BTreeMap<EndpointId, Vec<Record<Diagnostic>>>;

/// The exit code of an `apply` an interrupt ended: 128 and `SIGINT`.
const INTERRUPTED: u8 = 130;

/// The verb [`run`] runs: `plan`, which prints the plans, or `apply`, which prints, asks and
/// publishes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    /// Print the plans, and change nothing.
    Plan,
    /// Print, ask and publish the plans.
    Apply,
}

impl From<Verb> for Seeding {
    /// Returns what a missing root seed becomes: created by `apply`, refused by `plan`.
    fn from(verb: Verb) -> Seeding {
        match verb {
            Verb::Plan => Seeding::Refuse,
            Verb::Apply => Seeding::Create,
        }
    }
}

/// The files a run writes beside `cluster.toml` when they change: the cluster's flake, its lock,
/// and `cluster.lock`.
const WRITTEN: [&str; 3] = [build::FLAKE, build::FLAKE_LOCK, declaration::LOCK];

/// Returns the bytes of each of [`WRITTEN`] in `dir`, `None` for one that is absent.
fn written(dir: &Path) -> [Option<Vec<u8>>; 3] {
    WRITTEN.map(|name| fs_err::read(dir.join(name)).ok())
}

/// Returns `plan`'s closing line: each of [`WRITTEN`] whose bytes differ between `before` and
/// `after`, or `None` when it wrote none.
fn wrote(before: &[Option<Vec<u8>>; 3], after: &[Option<Vec<u8>>; 3]) -> Option<String> {
    let changed: Vec<&str> = WRITTEN
        .iter()
        .zip(before.iter().zip(after))
        .filter(|(_, (before, after))| before != after)
        .map(|(name, _)| *name)
        .collect();
    (!changed.is_empty()).then(|| format!("wrote {}", changed.join(", ")))
}

/// Runs `verb` over the declaration `settings` names: reads the root seed, or under
/// [`Verb::Apply`] creates it for a cluster yet to be locked ([`bootstrap::root`]); plans both
/// sections at once, prints them, and under [`Verb::Apply`] asks and publishes each. An
/// infrastructure directory that declares no cluster has an empty machines section. Returns the
/// run's exit code: a failure unless both sections succeed.
///
/// # Errors
///
/// The infrastructure directory or the cluster failing to be found, and the root seed failing
/// to read or create, which both sections need.
pub(crate) async fn run(settings: &Settings, verb: Verb) -> Result<ExitCode> {
    let infrastructure = settings.infrastructure()?;
    let layout = Layout::stdout();
    let declared = settings.declared(&infrastructure)?;
    let written = declared
        .as_ref()
        .map(|(_, dir)| (dir.clone(), written(dir)));
    let root = bootstrap::root(settings, declared.as_ref(), verb.into())?;
    let services = || Services::plan(&infrastructure, &root);
    let (cluster, belmont, mut daemon) = match open(declared.as_ref(), &root).await {
        Ok(Some(opened)) => opened,
        Ok(None) => return Ok(sections(Ok(None), services().await, &written, verb, layout).await),
        Err(error) => {
            return Ok(sections(Err(error), services().await, &written, verb, layout).await);
        }
    };
    let applied = cluster.close_after(async {
        let flake = build::Flake::new(&mut daemon, &cluster.declaration, &infrastructure, &belmont)
            .await
            .context("failed to lock the cluster's flake and add it to the store");
        let flake = match flake {
            Ok(flake) => flake,
            Err(error) => {
                return sections(Err(error), services().await, &written, verb, layout).await;
            }
        };
        let (machines, services) = tokio::join!(
            Context::new(&cluster, &flake, &root, &mut daemon),
            services()
        );
        sections(machines.map(Some), services, &written, verb, layout).await
    });
    Ok(applied.await)
}

/// Opens the cluster `declared` names, its name and directory, under `root`: its declaration,
/// the belmont its flake locks, the local nix daemon, and the cluster's endpoint; `None` when
/// the infrastructure directory declares no cluster.
async fn open(
    declared: Option<&(Name, PathBuf)>,
    root: &Seed<Root>,
) -> Result<Option<(Cluster, FlakeRef, Daemon)>> {
    let Some((_, dir)) = declared else {
        return Ok(None);
    };
    let declaration = settings::open(dir, root)?;
    let belmont = locked::belmont(declaration.belmont())?;
    let daemon = Daemon::connect()
        .await
        .context("failed to connect to the local nix daemon")?;
    let cluster = Cluster::new(declaration, root).await?;
    Ok(Some((cluster, belmont, daemon)))
}

/// Returns `result`'s value, or reports its error as `section`'s and adds `section` to `failed`.
fn reported<T>(
    section: &'static str,
    result: Result<T>,
    failed: &mut BTreeSet<&'static str>,
) -> Option<T> {
    result
        .inspect_err(|error| {
            eprintln!("{} {section}: {error:?}", crate::Error);
            failed.insert(section);
        })
        .ok()
}

/// Prints the plans of `machines`, `None` when no cluster is declared, and `services`, each its
/// section's or why it has none, laid out for `layout`, a blank line between them. Under
/// [`Verb::Plan`], prints each question `apply` would ask, and names each file of [`WRITTEN`]
/// that differs from `written`, the cluster's directory with the files before the run. Under
/// [`Verb::Apply`], asks each section's questions, publishes the services, then the machines,
/// and prints the [`Summary`]. A failure of one section is reported and the other runs on.
/// Returns the run's exit code: the machines' when it is a failure, as an interrupt's, and
/// otherwise a failure when either section failed.
async fn sections(
    machines: Result<Option<(Plan, Context<'_>)>>,
    services: Result<Services>,
    written: &Option<(PathBuf, [Option<Vec<u8>>; 3])>,
    verb: Verb,
    layout: Layout,
) -> ExitCode {
    let mut failed = BTreeSet::new();
    let machines = reported("machines", machines, &mut failed);
    let services = reported("services", services, &mut failed);
    let plans = machines
        .as_ref()
        .map(|machines| machines.as_ref().map(|(plan, _)| plan));
    print!("{}", render(plans, services.as_ref(), &layout));
    if services.as_ref().is_some_and(Services::failed) {
        failed.insert("services");
    }
    let machines = machines.flatten();
    if verb == Verb::Plan {
        let questions: Vec<String> = machines
            .iter()
            .filter_map(|(plan, _)| plan.question())
            .chain(services.iter().flat_map(Services::questions))
            .collect();
        if !questions.is_empty() {
            println!();
        }
        let table = layout.table([]);
        for question in questions {
            let line = Line::new(Mark::Ask, layout::Name::default()).with(Detail::Text(question));
            println!("{}", table.line(&line));
        }
        if let Some(line) = written
            .as_ref()
            .and_then(|(dir, before)| wrote(before, &self::written(dir)))
        {
            eprintln!("{line}");
        }
        return if failed.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    println!();
    let machines = machines.and_then(|(plan, context)| {
        reported("machines", plan.ask(&layout), &mut failed)
            .flatten()
            .map(|answers| (answers, context))
    });
    let services =
        services.and_then(|services| reported("services", services.ask(&layout), &mut failed));
    let mut summary = Summary::default();
    let live = Live::new(&layout);
    if let Some(services) = services {
        let published = services.publish(&layout, &live).await;
        let published = reported("services", published, &mut failed);
        summary.changes = published.unwrap_or_default();
    }
    let code = match machines {
        Some((answers, context)) => reported(
            "machines",
            answers.publish(context, &layout, &live).await,
            &mut failed,
        ),
        None => None,
    };
    let code = code.map(|(code, hosts)| {
        summary.hosts = hosts;
        code
    });
    summary.failed.clone_from(&failed);
    println!("{summary}");
    match code {
        Some(code) if code != ExitCode::SUCCESS => code,
        _ if !failed.is_empty() => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    }
}

/// Returns the plans laid out for `layout`, a blank line between them: the machines', or that no
/// cluster is declared, then the services'; each `None` when its section failed. Their totals
/// in words close them.
fn render(machines: Option<Option<&Plan>>, services: Option<&Services>, layout: &Layout) -> String {
    let hosts = machines.flatten().map(Plan::count).unwrap_or_default();
    let resources = services.map(Services::count).unwrap_or_default();
    let machines = machines.map(|plan| match plan {
        Some(plan) => plan.render(layout),
        None => format!("{}  no cluster in {CLUSTERS}/\n", Heading("machines")),
    });
    let services = services.map(|services| services.render(layout));
    let sections: Vec<String> = [machines, services]
        .into_iter()
        .flatten()
        .filter(|section| !section.is_empty())
        .collect();
    let totals = layout.totals(hosts.words("host").chain(resources.words("resource")));
    format!("{}\n{totals}\n", sections.join("\n"))
}

/// What an `apply` did, as its last line says: the sections that failed, how each host it waited
/// for ended, and each change to the services.
#[derive(Debug, Default)]
struct Summary {
    failed: BTreeSet<&'static str>,
    hosts: Count,
    changes: Count,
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

/// The folds of the log a plan reads: the newest `Declaration`, and each host's status.
type Folded = (Declarations, watch::Receiver<Statuses>);

/// Folds the topics of [`Folded`] from `log`.
async fn fold(log: &Log) -> log::Result<Folded> {
    let declarations = log.fold(Declaration::newest).await?;
    let statuses = log.fold(Statuses::insert).await?;
    Ok((declarations, statuses))
}

/// What a plan is read against, as its first line says.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Against {
    /// Nothing: the log did not answer.
    Nothing,
    /// The newest `Declaration` the log holds, or none.
    Newest(Option<Record<Declaration>>),
}

impl Against {
    /// Returns the newest `Declaration` the log holds, when it answered and holds one.
    fn newest(&self) -> Option<&Record<Declaration>> {
        match self {
            Against::Nothing | Against::Newest(None) => None,
            Against::Newest(Some(newest)) => Some(newest),
        }
    }
}

/// What the machines section decided before it changes anything: the `Declaration` it appends
/// and what it is read against, this Mac's darwin host and its change, and the guests this Mac
/// creates. [`Plan::render`] lays it out for standard output.
#[derive(Debug)]
struct Plan {
    /// The cluster's name.
    cluster: Name,
    /// The name of the log's host.
    log: Name,
    against: Against,
    record: Declaration,
    /// This Mac's darwin host, how its system differs from the one the Mac runs, and the system.
    mac: Option<(Name, Change, System)>,
    /// This Mac's host name, when it names no declared host and the Mac is taken for the one
    /// darwin host declared, which [`Plan::ask`] confirms.
    unnamed: Option<String>,
    /// The guests of this Mac whose disk is absent, which it creates.
    guests: BTreeSet<Name>,
    /// What changes on each host whose system changes, where both systems' configurations read:
    /// [`SystemConfiguration::changes`].
    changes: BTreeMap<Name, Vec<String>>,
}

impl Plan {
    /// Returns the line of each host: each NixOS host's against the newest `Declaration`, each
    /// guest this Mac creates as new, and this Mac's against the system it runs.
    fn lines(&self) -> Vec<Line> {
        let newest = self.against.newest().map(|newest| &newest.payload);
        let hosts = self
            .record
            .plan(newest)
            .into_iter()
            .map(|(host, _, change, system)| {
                let mark = if self.guests.contains(&host) {
                    Mark::New
                } else {
                    change.into()
                };
                let detail = self.detail(&host, mark, &system);
                Line::new(mark, host.as_str().into()).with(detail)
            });
        let mac = self.mac.iter().map(|(host, change, system)| {
            let mark = (*change).into();
            Line::new(mark, host.as_str().into()).with(self.detail(host, mark, system))
        });
        hosts.chain(mac).collect()
    }

    /// Returns what `host`'s line, of `mark`, says of its system `system`: `new`, or `new guest`
    /// for a guest this Mac creates, and the system's short hash for a new host; what changes and the short hash for a host whose
    /// changes read; and otherwise the system's version and short hash.
    fn detail(&self, host: &Name, mark: Mark, system: &System) -> Detail {
        let hash = system.store_path().short().to_string();
        let hash = hash
            .rsplit_once(' ')
            .map_or(hash.as_str(), |(_, hash)| hash);
        match (mark, self.changes.get(host)) {
            (Mark::New, _) if self.guests.contains(host) => {
                Detail::Text(format!("new guest {hash}"))
            }
            (Mark::New, _) => Detail::Text(format!("new {hash}")),
            (Mark::Change, Some(changes)) if !changes.is_empty() => {
                let mut items = changes.clone();
                if let Some(last) = items.last_mut() {
                    last.push_str(&format!(" {hash}"));
                }
                Detail::Items(items)
            }
            _ => Detail::Text(version(host, system)),
        }
    }

    /// Returns the table of the section's lines, laid out for `layout`.
    fn table(&self, layout: &Layout) -> Table {
        layout.table(self.lines().iter().map(|line| &line.name))
    }

    /// Returns the section's heading: the cluster, and when the apply the plan is read against
    /// was made, or why every host is new.
    fn heading(&self, layout: &Layout) -> String {
        let against = match &self.against {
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
    fn count(&self) -> Count {
        self.lines().iter().map(|line| line.mark).collect()
    }

    /// Returns the section laid out for `layout`: its heading and each host's line.
    fn render(&self, layout: &Layout) -> String {
        let table = self.table(layout);
        let lines: String = self
            .lines()
            .iter()
            .map(|line| table.line(line) + "\n")
            .collect();
        format!("{}\n{lines}", self.heading(layout))
    }
}

/// What the machines section acts through once its plan is answered: the cluster and its log,
/// the flake, the root seed, the local nix daemon, the closures held in memory and the derivations
/// whose closures are not, this Mac with its system's derivation, and the log's folds when the log
/// answered the plan.
struct Context<'a> {
    cluster: &'a Cluster,
    flake: &'a build::Flake<'a>,
    root: &'a Seed<Root>,
    daemon: &'a mut Daemon,
    store: Store,
    held: Vec<TempTag>,
    reused: Vec<Derivation<System>>,
    mac: Option<(Mac<'a>, Derivation<System>)>,
    log: Log,
    folded: Option<Folded>,
}

impl<'a> Context<'a> {
    /// Evaluates every host of `cluster` through `flake` and folds the log, then adds the closure of
    /// each host whose system the log's newest `Declaration` does not name to a store in memory
    /// through `daemon`, and finds this Mac and its guests whose disk is absent; returns the plan
    /// decided and what acting on it takes.
    ///
    /// # Errors
    ///
    /// A host failing to evaluate or its closure failing to add, and the log refusing the fold of
    /// skipped declarations.
    async fn new(
        cluster: &'a Cluster,
        flake: &'a build::Flake<'a>,
        root: &'a Seed<Root>,
        daemon: &'a mut Daemon,
    ) -> Result<(Plan, Context<'a>)> {
        let declaration = &cluster.declaration;
        let store = Store::memory(cluster.endpoint());
        let (log, log_host) = cluster.log();
        let ids = declaration.topology().hosts();
        let nodename = darwin::nodename();
        let mac = Mac::find(declaration, root, &nodename);
        // Hosts and the Mac's system evaluate at once, and the log folds beside them.
        let evaluating = async {
            let evaluated = stream::iter(ids)
                .map(|(host, &id)| async move {
                    let declared = declaration.host(host)?;
                    let derivation = flake.system(declared).await;
                    let derivation =
                        derivation.with_context(|| format!("failed to evaluate host `{host}`"))?;
                    let builder =
                        build::builder(declaration, declared).map(|builder| ids[builder.name()]);
                    Ok::<_, anyhow::Error>((host, id, builder, derivation))
                })
                .buffered(ids.len());
            evaluated.try_collect::<Vec<_>>().await
        };
        let folding = async {
            let folded = fold(&log).await.ok();
            if folded.is_some() {
                warn_skipped(&log, &log_host).await?;
            }
            Ok::<_, anyhow::Error>(folded)
        };
        let evaluating_mac = async {
            match &mac {
                Some(mac) => mac.system(flake).await.map(Some),
                None => Ok(None),
            }
        };
        let (evaluated, derivation, folded) =
            tokio::try_join!(evaluating, evaluating_mac, folding)?;
        let mac = mac.zip(derivation);
        let against = match &folded {
            Some((declarations, ..)) => Against::Newest(declarations.borrow().clone()),
            None => Against::Nothing,
        };
        let newest = against.newest().map(|newest| &newest.payload);
        // A host whose system the newest declaration names keeps that build's closure, which the
        // object hosts hold; the closure of any other is added to the store, in order, through
        // the one daemon.
        let mut builds = BTreeMap::new();
        let mut held = Vec::new();
        let mut reused = Vec::new();
        for (host, id, builder, derivation) in evaluated {
            let named = newest
                .and_then(|newest| newest.builds().get(&id))
                .filter(|named| named.system() == System::from(&derivation));
            let build = match named {
                Some(named) => {
                    reused.push(derivation.clone());
                    Build {
                        derivation,
                        closure: named.closure,
                        builder,
                    }
                }
                None => {
                    let (build, tag) = add(&store, derivation, builder, daemon)
                        .await
                        .with_context(|| format!("failed to add host `{host}` to the store"))?;
                    held.push(tag);
                    build
                }
            };
            builds.insert(id, build);
        }
        let record = Declaration::new(declaration.topology().clone(), builds)?;
        if mac.is_none() && cfg!(target_os = "macos") {
            eprintln!(
                "this Mac matches no declared host (host name `{nodename}`); the Mac is left as \
                 it is"
            );
        }
        let guests = mac
            .iter()
            .flat_map(|(mac, _)| mac.guests())
            .filter(|guest| !build::disk(guest.name()).exists())
            .map(|guest| guest.name().clone())
            .collect();
        let mut changes = BTreeMap::new();
        for (host, id, change, _) in record.plan(newest) {
            let held = newest.and_then(|newest| newest.builds().get(&id));
            let build = record.builds().get(&id);
            let (Change::Changes, Some(held), Some(build)) = (change, held, build) else {
                continue;
            };
            let held = SystemConfiguration::of_derivation(held.derivation.drv_path(), daemon);
            let Some(held) = held.await else { continue };
            let declared = SystemConfiguration::of_derivation(build.derivation.drv_path(), daemon);
            if let Some(declared) = declared.await {
                changes.insert(host, held.changes(&declared));
            }
        }
        if let Some((mac, derivation)) = &mac {
            let running = SystemConfiguration::of_toplevel(Path::new(System::CURRENT));
            let declared = SystemConfiguration::of_derivation(derivation.drv_path(), daemon);
            if let (Some(running), Some(declared)) = (running, declared.await) {
                changes.insert(mac.host().name().clone(), running.changes(&declared));
            }
        }
        let plan = Plan {
            cluster: declaration.name().clone(),
            log: log_host,
            against,
            record,
            mac: mac.as_ref().map(|(mac, derivation)| {
                let system = System::from(derivation);
                (mac.host().name().clone(), darwin::change(&system), system)
            }),
            unnamed: mac
                .as_ref()
                .filter(|(mac, _)| !mac.named(&nodename))
                .map(|_| nodename.clone()),
            guests,
            changes,
        };
        let context = Context {
            cluster,
            flake,
            root,
            daemon,
            store,
            held,
            reused,
            mac,
            log,
            folded,
        };
        Ok((plan, context))
    }
}

impl Answers {
    /// Makes the plan's changes through `context`: switches this Mac and brings up the guests it
    /// creates, reads the log again when the plan could not, and appends the `Declaration`; then
    /// waits until an object host holds its closures, follows the cluster, printing each host's
    /// line laid out for `layout`, and returns the section's exit code with the count of how each
    /// host ended.
    ///
    /// # Errors
    ///
    /// Any step before the append, with nothing appended; the append refused; and, with the
    /// declaration standing, no object host taking the closures.
    async fn publish(
        self,
        context: Context<'_>,
        layout: &Layout,
        live: &Live,
    ) -> Result<(ExitCode, Count)> {
        let plan = self.into_plan();
        let table = plan.table(layout);
        let switched_mac = plan
            .mac
            .as_ref()
            .is_some_and(|(_, change, _)| *change != Change::Unchanged);
        let mut marks = Vec::new();
        let log_host = plan.log.clone();
        let reading = format!("failed to read the log of host `{log_host}`");
        let Context {
            cluster,
            flake,
            root,
            daemon,
            store,
            mut held,
            reused,
            mac,
            log,
            folded,
        } = context;
        let Plan {
            record,
            against,
            guests,
            ..
        } = plan;
        let newest = against.newest();
        let plan = record.plan(newest.map(|newest| &newest.payload));
        let ((declarations, statuses), object_hosts) = async {
            if let Some((mac, derivation)) = &mac {
                let host = mac.host();
                mac.authorize(derivation)?;
                let mut bar = live.bar(table, &host.name().as_str().into(), "switching");
                let switched = mac.switch(derivation, daemon, &mut bar).await;
                let line = activated(mac, switched_mac, &switched);
                marks.push(line.mark);
                bar.finish(&line);
                switched?;
                let guests = guests
                    .iter()
                    .map(|guest| cluster.declaration.host(guest))
                    .collect::<Result<Vec<_>, _>>()?;
                bootstrap::guests(cluster, flake, root, mac, &guests, daemon).await?;
            }
            let folded = match folded {
                Some(folded) => folded,
                None => {
                    let folded = fold(&log).await.context(reading.clone())?;
                    warn_skipped(&log, &log_host).await?;
                    folded
                }
            };
            let object_hosts = reachable(cluster).await?;
            Ok::<_, anyhow::Error>((folded, object_hosts))
        }
        .await?;

        let waiting: Vec<_> = plan
            .iter()
            .filter(|(_, id, change, system)| statuses.borrow().awaits(*id, *change, system))
            .map(|(host, id, _, system)| {
                let builder = record.heard(*id).nth(1);
                (host.clone(), *id, builder, system.clone())
            })
            .collect();

        let authors: BTreeSet<EndpointId> = waiting
            .iter()
            .flat_map(|(_, id, ..)| record.heard(*id))
            .map(EndpointId::from)
            .collect();

        // The closures of the systems the log's declaration names are served from this store too,
        // for an object host to fetch.
        for derivation in reused {
            let (_, tag) = closure::add(&store, derivation.drv_path(), daemon)
                .await
                .with_context(|| {
                    format!("failed to add `{}` to the store", derivation.drv_path())
                })?;
            held.push(tag);
        }
        let router = Router::builder(cluster.endpoint().clone())
            .accept(object::ALPN, store.clone())
            .spawn();
        let builds = record.builds().values();
        let closures: BTreeSet<Closure> = builds.map(|build| build.closure).collect();
        let planned = newest.map(|newest| newest.offset);
        let mut writer = log.writer().after(planned);
        let appended = writer.append(&record).await.map_err(|error| match error {
            log::Error::Conflict { .. } => {
                anyhow!("declaration superseded by another apply; run `belmont plan` again")
            }
            error if error.is_timeout() => anyhow::Error::from(error).context(format!(
                "timed out waiting for log host `{log_host}` to confirm the declaration; check \
                 with `belmont read declaration`"
            )),
            error => anyhow::Error::from(error),
        })?;
        tracing::info!(%appended, "appended the declaration");

        let object_host = hold(&store, &object_hosts, &closures)
            .await
            .context("failed to deliver the published systems")?;
        tracing::info!(%object_host, closures = closures.len(), "an object host holds the closures");

        let deploys = log.fold(Deploys::insert).await.context(reading.clone())?;
        let insert = move |diagnostics: &mut Diagnostics, record: Record<Diagnostic>| {
            if authors.contains(&record.author) {
                diagnostics.entry(record.author).or_default().push(record);
            }
        };
        let diagnostics = log.after(appended).fold(insert).await.context(reading)?;
        let mut report = Report::new(appended, waiting.into_iter());
        let folds = Folds {
            declarations,
            deploys,
            statuses: statuses.clone(),
            diagnostics,
        };
        let outcome = follow(&mut report, live, table, folds).await?;
        drop(held);
        router.shutdown().await.ok();
        let code = match outcome {
            None => ExitCode::from(INTERRUPTED),
            Some(Outcome::Failed) => ExitCode::FAILURE,
            Some(_) => ExitCode::SUCCESS,
        };
        Ok((code, marks.into_iter().chain(report.marks()).collect()))
    }
}

/// Returns the Mac's line once [`Mac::switch`] ended with `switched`: running, naming the file of
/// its activation's output when it `activated` a system; or failed with the error and the
/// output's last lines.
fn activated(mac: &Mac<'_>, activated: bool, switched: &Result<System>) -> Line {
    let host = mac.host().name();
    let output = format!("output in {}", mac.output().display());
    match switched {
        Ok(_) if activated => progressed(host, &Progress::Running).with(Detail::Text(output)),
        Ok(_) => progressed(host, &Progress::Running),
        Err(error) => {
            let failure = Failure::Switch(format!("{error:#}"));
            let lines = std::iter::once(failure.to_string())
                .chain(mac.output_tail(LOG_LINES))
                .chain(std::iter::once(output));
            Line::new(Mark::Failed, host.as_str().into())
                .with(Detail::Text(lines.collect::<Vec<_>>().join("\n")))
        }
    }
}

/// Returns whether the host `id` answers on exec's protocol within [`QUIET`], tried every
/// [`log::ANSWER`]: once its new machine runs, only that machine can.
pub(crate) async fn answers(cluster: &Cluster, id: Id<Host>) -> bool {
    let tries = async {
        loop {
            let connecting = cluster.endpoint().connect(EndpointId::from(id), exec::ALPN);
            if let Ok(Ok(_)) = tokio::time::timeout(log::ANSWER, connecting).await {
                return;
            }
            tokio::time::sleep(log::ANSWER).await;
        }
    };
    tokio::time::timeout(QUIET, tries).await.is_ok()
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

/// Returns `host`'s line at `progress`: building and switching in progress, running done, and a
/// failure with its error.
pub(crate) fn progressed(host: &Name, progress: &Progress) -> Line {
    let line = Line::new(progress.into(), host.as_str().into());
    match progress {
        Progress::Pending => line.with(Detail::text("building")),
        Progress::Built => line.with(Detail::text("switching")),
        Progress::Running => line,
        Progress::Failed(failure) => line.with(Detail::Text(failure.to_string())),
    }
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

/// What `apply` waits for once it has appended: the declaration's offset, and each host whose
/// system changes.
#[derive(Debug)]
struct Report {
    declaration: Offset,
    hosts: BTreeMap<Name, Waited>,
}

/// A host `apply` waits for: its id, its builder, its system, and the progress last printed.
#[derive(Debug)]
struct Waited {
    id: Id<Host>,
    builder: Option<Id<Host>>,
    system: System,
    progress: Progress,
}

impl Report {
    /// Returns the report of the declaration at `declaration` over `hosts`, each with its id, its
    /// builder and its system, and each pending.
    fn new(
        declaration: Offset,
        hosts: impl Iterator<Item = (Name, Id<Host>, Option<Id<Host>>, System)>,
    ) -> Report {
        let hosts = hosts.map(|(host, id, builder, system)| {
            let progress = Progress::Pending;
            let waited = Waited {
                id,
                builder,
                system,
                progress,
            };
            (host, waited)
        });
        Report {
            declaration,
            hosts: hosts.collect(),
        }
    }

    /// Reads each host's progress from the folds and `declaration`, the newest `Declaration`,
    /// and returns the line of each host whose progress changed. Progress is read
    /// once the declaration fold holds the report's declaration. A failed build's detail holds
    /// the build's log from `diagnostics`.
    fn update(
        &mut self,
        declaration: Option<&Record<Declaration>>,
        deploys: &Deploys,
        statuses: &Statuses,
        diagnostics: &Diagnostics,
    ) -> Vec<(Name, Line)> {
        let Some(declaration) = declaration.filter(|newest| newest.offset == self.declaration)
        else {
            return Vec::new();
        };
        let folds = protocol::Folds::new(declaration, deploys, statuses);
        let mut changed = Vec::new();
        for (host, waited) in &mut self.hosts {
            if waited.progress.is_final() {
                continue;
            }
            let Some(progress) = folds.progress(waited.id) else {
                continue;
            };
            let deploy = folds.deploy(waited.id);
            if progress != waited.progress {
                let line = match (&progress, deploy) {
                    (Progress::Failed(failure @ Failure::Build(_)), Some(deploy)) => {
                        let log = std::iter::once(failure.to_string())
                            .chain(build_log(diagnostics, deploy))
                            .collect::<Vec<_>>()
                            .join("\n");
                        Line::new(Mark::Failed, host.as_str().into()).with(Detail::Text(log))
                    }
                    (progress, _) => progressed(host, progress),
                };
                changed.push((host.clone(), line));
                waited.progress = progress;
            }
        }
        changed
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
        let newest = diagnostics.get(&EndpointId::from(author))?.last()?;
        let line = newest.payload.message.lines().next()?;
        Some(line.split(' ').map(stored).collect::<Vec<_>>().join(" "))
    }

    /// Returns the line of each host still on its way once [`QUIET`] passes, with what it waits
    /// for.
    fn pending(&self) -> Vec<(Name, Line)> {
        self.hosts
            .iter()
            .filter(|(_, waited)| !waited.progress.is_final())
            .map(|(host, waited)| {
                let system = version(host, &waited.system);
                let detail = match waited.progress {
                    Progress::Built => format!("built; no switch to {system} reported"),
                    _ => format!("no build of {system} reported"),
                };
                let line = Line::new(Mark::Working, host.as_str().into());
                (host.clone(), line.with(Detail::Text(detail)))
            })
            .collect()
    }

    /// Returns the mark of each host's progress.
    fn marks(&self) -> impl Iterator<Item = Mark> + '_ {
        self.hosts.values().map(|waited| (&waited.progress).into())
    }

    /// Returns how the report's hosts stand together.
    fn outcome(&self) -> Outcome {
        self.hosts.values().map(|waited| &waited.progress).collect()
    }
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

/// Returns the messages of the last [`LOG_LINES`] of `diagnostics` that the author of `deploy`, a
/// failed build's, forwarded before it: the build's log, which a builder forwards before its
/// `Deploy`.
fn build_log<'a>(
    diagnostics: &'a Diagnostics,
    deploy: &Record<Deploy>,
) -> impl Iterator<Item = String> + 'a {
    let before: Vec<_> = diagnostics
        .get(&deploy.author)
        .into_iter()
        .flatten()
        .filter(|diagnostic| diagnostic.offset < deploy.offset)
        .collect();
    let skipped = before.len().saturating_sub(LOG_LINES);
    before
        .into_iter()
        .skip(skipped)
        .map(|diagnostic| diagnostic.payload.message.clone())
}

/// The folds `apply` follows once it has appended.
struct Folds {
    declarations: Declarations,
    deploys: watch::Receiver<Deploys>,
    statuses: watch::Receiver<Statuses>,
    diagnostics: watch::Receiver<Diagnostics>,
}

/// Follows the folds, each of `report`'s hosts a bar of `live` in `table` showing its phase and
/// its step, until every host is running or failed, a newer declaration supersedes the report's,
/// [`QUIET`] passes with nothing heard, or an interrupt comes; each bar settles into its host's
/// final line. Returns how the report's hosts then stand, or `None` after an interrupt.
async fn follow(
    report: &mut Report,
    live: &Live,
    table: Table,
    folds: Folds,
) -> Result<Option<Outcome>> {
    let Folds {
        mut declarations,
        mut deploys,
        mut statuses,
        mut diagnostics,
    } = folds;
    let mut bars: BTreeMap<Name, Bar> = report
        .hosts
        .keys()
        .map(|host| {
            (
                host.clone(),
                live.bar(table, &host.as_str().into(), "building"),
            )
        })
        .collect();
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let mut deadline = Instant::now() + QUIET;
    let mut count = 0;
    loop {
        let changed = report.update(
            declarations.borrow_and_update().as_ref(),
            &deploys.borrow_and_update(),
            &statuses.borrow_and_update(),
            &diagnostics.borrow_and_update(),
        );
        if !changed.is_empty() {
            deadline = Instant::now() + QUIET;
        }
        for (host, line) in changed {
            match line.mark {
                Mark::Working => {
                    if let Some(bar) = bars.get_mut(&host) {
                        bar.phase(&line.summary());
                    }
                }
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
        let superseded = declarations
            .borrow_and_update()
            .as_ref()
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
            changed = deploys.changed() => changed.map_err(|_| ended())?,
            changed = statuses.changed() => changed.map_err(|_| ended())?,
            changed = declarations.changed() => changed.map_err(|_| ended())?,
            changed = diagnostics.changed() => {
                changed.map_err(|_| ended())?;
                let held = diagnostics.borrow().values().map(Vec::len).sum::<usize>();
                if held > count {
                    count = held;
                    deadline = Instant::now() + QUIET;
                }
            }
            () = sleep_until(deadline) => {
                for (host, line) in report.pending() {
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

/// Adds the closure of `derivation`'s `.drv` file to `store` from the store `daemon` holds, and
/// returns the host's build, built by `builder`, with the temporary tag that holds the closure.
async fn add(
    store: &Store,
    derivation: Derivation<System>,
    builder: Option<Id<Host>>,
    daemon: &mut Daemon,
) -> Result<(Build, TempTag)> {
    let (closure, tag) = closure::add(store, derivation.drv_path(), daemon)
        .await
        .with_context(|| format!("failed to add `{}` to the store", derivation.drv_path()))?;
    let build = Build {
        derivation,
        closure,
        builder,
    };
    Ok((build, tag))
}

/// Returns the name of the first of `object_hosts` to hold every one of `closures`, which `store`
/// provides on this process's endpoint, within [`HOLD`].
async fn hold(
    store: &Store,
    object_hosts: &[(Name, EndpointId)],
    closures: &BTreeSet<Closure>,
) -> Result<Name> {
    let observed = object_hosts.iter().map(|(name, id)| {
        Box::pin(async move {
            let held = closures
                .iter()
                .map(|closure| store.await_completion(closure::content(*closure), *id));
            try_join_all(held)
                .await
                .with_context(|| format!("failed to send the systems to object host `{name}`"))?;
            Ok::<_, anyhow::Error>(name.clone())
        })
    });
    tokio::time::timeout(HOLD, select_ok(observed))
        .await
        .map_err(|_| {
            anyhow!(
                "timed out sending the systems to an object host after {}",
                layout::duration(HOLD)
            )
        })
        .and_then(|held| held.map(|(name, _)| name))
}

/// Returns each object host that answers on the object store's protocol within
/// [`log::ANSWER`], by name.
async fn reachable(cluster: &Cluster) -> Result<Vec<(Name, EndpointId)>> {
    let topology = cluster.declaration.topology();
    let attempts = topology.roles().object().iter().map(|name| async move {
        let id = topology.hosts()[name].into();
        let host = format!("failed to connect to object host `{name}`");
        let connecting = cluster.endpoint().connect(id, object::ALPN);
        let connected = match tokio::time::timeout(log::ANSWER, connecting).await {
            Ok(connected) => connected.with_context(|| host.clone()),
            Err(_) => Err(anyhow!(
                "timed out connecting to object host `{name}` after {}",
                layout::duration(log::ANSWER)
            )),
        };
        (name.clone(), id, connected)
    });
    let mut reachable = Vec::new();
    let mut refusals = Vec::new();
    for (name, id, connected) in join_all(attempts).await {
        match connected {
            Ok(_) => reachable.push((name, id)),
            Err(error) => refusals.push(format!("{error:#}")),
        }
    }
    if reachable.is_empty() {
        bail!("no object host reachable: {}", refusals.join("; "));
    }
    Ok(reachable)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use nix::StorePath;
    use protocol::Status;

    use super::*;

    // `plan`'s closing line names each file it wrote, and is absent when it wrote none.
    #[test]
    fn plan_names_the_files_it_wrote() {
        let dir = tempfile::tempdir().expect("a directory");
        let before = written(dir.path());
        assert_eq!(wrote(&before, &written(dir.path())), None);
        fs_err::write(dir.path().join(build::FLAKE_LOCK), "{}").expect("a flake.lock");
        fs_err::write(dir.path().join(declaration::LOCK), "version = 1\n").expect("a cluster.lock");
        assert_eq!(
            wrote(&before, &written(dir.path())).as_deref(),
            Some("wrote flake.lock, cluster.lock")
        );
    }

    /// A store in a temporary directory, the daemon serving it over its standard streams, and its
    /// root.
    struct TestStore {
        daemon: Daemon,
        root: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl TestStore {
        async fn new() -> TestStore {
            let dir = tempfile::tempdir().expect("a directory");
            let root = dir.path().canonicalize().expect("the directory's path");
            TestStore {
                daemon: Daemon::spawn(&root).await.expect("the daemon"),
                root,
                _dir: dir,
            }
        }
    }

    /// Two hosts' systems on two platforms, each built from a dependency of its own platform and
    /// one shared source.
    const SYSTEMS: &str = r#"
      let
        shared = builtins.toFile "shared" "shared";
        dependency = system: derivation {
          name = "dependency-${system}"; inherit system shared;
          builder = "/bin/sh"; args = [ "-c" "echo > $out" ];
        };
        host = system: derivation {
          name = "system-${system}"; inherit system;
          dependency = dependency system;
          builder = "/bin/sh"; args = [ "-c" "echo > $out" ];
        };
      in { x86_64 = host "x86_64-linux"; aarch64 = host "aarch64-linux"; }
    "#;

    // The closure `apply` publishes for a host, installed into an empty store, is exactly the
    // requisites of the host's derivation, and holds no path of the other host's platform.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs this machine's nix daemon to build"]
    async fn published_closure_is_the_derivations_requisites() {
        let mut evaluated = TestStore::new().await;
        let instantiate = |attribute: &str| {
            let expression = format!("({SYSTEMS}).{attribute}");
            nix::test_utils::instantiate::<System>(&evaluated.root, &expression)
        };
        let derivation = instantiate("x86_64");
        let other = instantiate("aarch64");
        let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await
            .expect("an endpoint");
        let store = Store::memory(&endpoint);
        let (build, _tag) = add(
            &store,
            derivation.clone(),
            Some(id(A)),
            &mut evaluated.daemon,
        )
        .await
        .expect("the closure");

        let mut installed = TestStore::new().await;
        closure::install(
            build.closure,
            Some(&store),
            &endpoint,
            [],
            &mut installed.daemon,
        )
        .await
        .expect("the installation");
        let requisites = nix::test_utils::requisites(&evaluated.root, derivation.drv_path());
        let held = nix::test_utils::held(&installed.root);
        assert_eq!(held, requisites);
        let foreign = nix::test_utils::requisites(&evaluated.root, other.drv_path());
        let shared: Vec<_> = held.intersection(&foreign).collect();
        assert_eq!(shared.len(), 1, "only the shared source: {shared:?}");
        assert!(shared[0].to_string().ends_with("-shared"), "{shared:?}");
    }

    const A: &str = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";
    const B: &str = "330e4b32bb0bed5b85fc62cf0ab5ef03b0d9c8b5ca02510d1913a248d0cca3fa";
    const OLD: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";
    const CLIENT: &str = "9f0d2e549fc723b164b3c05c01a596407725b4ba9090fed7e96c1650be296f93";

    /// The id of each host the tests name.
    const HOSTS: [(&str, &str); 4] = [("a", A), ("b", B), ("old", OLD), ("client", CLIENT)];
    const PROCESS: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn id(text: &str) -> Id<Host> {
        text.parse().expect("an id")
    }

    /// The system of `host` at `version`.
    fn system(host: &str, version: u8) -> System {
        let hash = format!("{version}").repeat(32);
        let path = format!("/nix/store/{hash}-nixos-system-{host}-26.11");
        nix::test_utils::system(path.parse::<StorePath>().expect("a store path"))
    }

    /// A declaration naming each of `hosts` at its version, built by `a`.
    fn declaration(hosts: &[(&str, u8)]) -> Declaration {
        let host_id = |host| {
            id(HOSTS
                .iter()
                .find(|(name, _)| *name == host)
                .expect("a host")
                .1)
        };
        let builds = hosts
            .iter()
            .map(|&(host, version)| {
                let toplevel = system(host, version);
                let drv = format!(
                    "/nix/store/{}-nixos-system-{host}-26.11.drv",
                    format!("{version}").repeat(32)
                );
                let build = Build {
                    derivation: nix::test_utils::derivation(
                        drv.parse().expect("a .drv"),
                        toplevel.store_path().clone(),
                    ),
                    closure: Closure::from([version; 32]),
                    builder: Some(id(A)),
                };
                (host_id(host), build)
            })
            .collect();
        let topology = protocol::Topology::new(
            HOSTS
                .iter()
                .map(|(host, text)| (name(host), id(text)))
                .collect(),
            protocol::Roles::new(name("a"), vec![name("a")], vec![name("a")]).expect("the roles"),
            BTreeMap::new(),
        )
        .expect("a topology");
        Declaration::new(topology, builds).expect("a declaration")
    }

    /// The plan of `declared` against `against`, in cluster `dev` whose log `a` holds, with no
    /// Mac, guest or resource.
    fn plan(declared: &[(&str, u8)], against: Against) -> Plan {
        Plan {
            cluster: name("dev"),
            log: name("a"),
            against,
            record: declaration(declared),
            mac: None,
            unnamed: None,
            guests: BTreeSet::new(),
            changes: BTreeMap::new(),
        }
    }

    /// Returns `text` without its ANSI styles.
    fn plain(text: &str) -> String {
        anstream::adapter::strip_str(text).to_string()
    }

    /// Returns `plan` as `plan` prints it to a pipe, without its styles: its lines.
    fn printed(plan: &Plan) -> Vec<String> {
        plain(&plan.render(&Layout::default()))
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The version and short hash of `host`'s system at `version`.
    fn shown(host: &str, version: u8) -> String {
        super::version(&name(host), &system(host, version))
    }

    // Against a recorded declaration of `a`, `b` and `old`, a declaration that keeps `a`, changes
    // `b`, adds `client` and drops `old` plans a heading, one line of each mark, in the order of
    // the hosts' names, each naming the system by its version and short hash;
    // against no declaration every host is new.
    #[test]
    fn plan_is_one_line_per_host_against_the_logs_declaration() {
        let newest = record(9, PROCESS, declaration(&[("a", 1), ("b", 1), ("old", 1)]));
        let declared = [("a", 1), ("b", 2), ("client", 1)];
        let against = Against::Newest(Some(newest));
        assert_eq!(
            printed(&plan(&declared, against)),
            [
                String::from("machines  dev · 2026-11-18T09:00:00Z"),
                format!("  = a       {}", shown("a", 1)),
                format!("  ~ b       {}", shown("b", 2)),
                String::from("  + client  new (11111111)"),
                format!("  - old     {}", shown("old", 1)),
            ]
        );
        assert_eq!(
            printed(&plan(&declared[..1], Against::Newest(None))),
            [
                String::from("machines  dev"),
                String::from("  + a  new (11111111)"),
            ]
        );
        assert_eq!(shown("a", 1), format!("26.11 ({})", "1".repeat(8)));
    }

    // A host whose two systems' configurations read says what changes, the store hash after;
    // the changes wrap at the terminal's width between changes.
    #[test]
    fn a_changed_host_says_what_changes() {
        let newest = record(9, PROCESS, declaration(&[("a", 1), ("b", 1)]));
        let changed = Plan {
            changes: BTreeMap::from([(
                name("b"),
                vec![
                    String::from("belmont 0.63.0 → 0.64.0"),
                    String::from("nixpkgs e713fda → 0c1d2e3"),
                    String::from("module modules/zsh changed"),
                    String::from("4 files added"),
                ],
            )]),
            ..plan(&[("a", 1), ("b", 2)], Against::Newest(Some(newest)))
        };
        assert_eq!(
            printed(&changed)[1..],
            [
                String::from("  = a  26.11 (11111111)"),
                String::from(
                    "  ~ b  belmont 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3 · module \
                     modules/zsh changed · 4 files added (22222222)"
                ),
            ]
        );
        let at_80 = plain(&changed.render(&terminal(80)));
        assert_eq!(
            at_80.lines().skip(2).collect::<Vec<_>>(),
            [
                "  ~ b  belmont 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3",
                "       module modules/zsh changed · 4 files added (22222222)",
            ]
        );
    }

    // A first run on a Mac whose host name names no host: the log, in a guest yet to exist, does
    // not answer, so the plan is against nothing and every host is new; the guest `a` is one this
    // Mac creates; the Mac's line is new; and the plan asks whether the Mac is host `laptop`.
    #[test]
    fn first_run_plans_against_nothing_and_asks_whether_the_mac_is_its_host() {
        let laptop = name("laptop");
        let first = Plan {
            mac: Some((laptop.clone(), Change::New, system("laptop", 1))),
            unnamed: Some(String::from("studio.local")),
            guests: BTreeSet::from([name("a")]),
            ..plan(&[("a", 1)], Against::Nothing)
        };
        assert_eq!(
            printed(&first),
            [
                String::from(
                    "machines  dev · log host `a` did not answer within 30s, so every host is \
                     new"
                ),
                String::from("  + a       new guest (11111111)"),
                String::from("  + laptop  new (11111111)"),
            ]
        );
        assert_eq!(first.confirms(), Some(("studio.local", &laptop)));
        assert_eq!(
            first.question().as_deref(),
            Some("this Mac's host name is `studio.local`; configure it as host `laptop`")
        );
    }

    // A Mac its host name names is never asked; its line reads against the system it runs.
    #[test]
    fn named_mac_is_not_asked() {
        let named = Plan {
            mac: Some((name("laptop"), Change::Unchanged, system("laptop", 1))),
            ..plan(&[("a", 1)], Against::Newest(None))
        };
        assert_eq!(
            printed(&named)[1..3],
            [
                String::from("  + a       new (11111111)"),
                format!("  = laptop  {}", shown("laptop", 1)),
            ]
        );
        assert_eq!(named.confirms(), None);
        assert_eq!(named.question(), None);
    }

    fn record<T>(offset: u64, author: &str, payload: T) -> Record<T> {
        Record {
            offset: Offset::from(offset),
            time: "2026-11-18T09:00:00Z".parse().expect("a time"),
            author: author.parse().expect("an endpoint id"),
            payload,
        }
    }

    /// Returns the `Deploy` of `host`'s build for the declaration at `declared` by `a`, the
    /// builder `declaration` assigns every host: the closure of the build of `version`, or the
    /// error.
    fn deploy(offset: u64, host: &str, declared: u64, result: Result<u8, &str>) -> Record<Deploy> {
        let result = result
            .map(|version| Closure::from([version; 32]))
            .map_err(str::to_owned);
        let deploy = Deploy {
            host: id(host),
            declaration: Offset::from(declared),
            result,
        };
        record(offset, A, deploy)
    }

    fn status(offset: u64, host: &str, version: u8, result: Result<(), &str>) -> Record<Status> {
        let status = Status::new(
            system(if host == A { "a" } else { "b" }, version),
            result.map_err(str::to_owned),
        );
        record(offset, host, status)
    }

    /// A report of declaration 10, waiting for `a` and `b` at version 2, its lines printed as
    /// `apply` prints them, and the folds of a recorded log.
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
            let hosts = [("a", A), ("b", B)]
                .map(|(host, text)| (name(host), id(text), Some(id(A)), system(host, 2)));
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

        /// Folds `deploys` and `statuses` in, and prints what changed.
        fn fold(&mut self, deploys: Vec<Record<Deploy>>, statuses: Vec<Record<Status>>) {
            for deploy in deploys {
                self.deploys.insert(deploy);
            }
            for status in statuses {
                self.statuses.insert(status);
            }
            let declaration = Some(&self.declaration);
            for line in self.report.update(
                declaration,
                &self.deploys,
                &self.statuses,
                &self.diagnostics,
            ) {
                self.printed.push(plain(&self.table.line(&line.1)));
            }
        }
    }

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
                "  … a  switching",
                "  ✓ a",
                "  ✗ b  build: error: builder failed\n       exit code 1",
            ]
        );
        assert_eq!(recorded.report.outcome(), Outcome::Failed);
    }

    // A recorded log: `a` forwards thirty lines of `b`'s build, then `b`'s failed `Deploy`, then
    // another line; `b`'s failed line holds the last 25 lines before the `Deploy`.
    #[test]
    fn a_failed_build_prints_its_last_lines() {
        let mut recorded = Recorded::new();
        for index in 1..=30u64 {
            let diagnostic = Diagnostic {
                unit: "belmont.service".into(),
                priority: protocol::Priority::Informational,
                time: "2026-11-18T09:00:00Z".parse().expect("a time"),
                message: format!("line {index}"),
            };
            let after = record(if index == 30 { 50 } else { 10 + index }, A, diagnostic);
            recorded
                .diagnostics
                .entry(after.author)
                .or_default()
                .push(after);
        }
        recorded.fold(
            vec![deploy(40, B, 10, Err("error: builder failed"))],
            vec![],
        );
        let indent = " ".repeat(7);
        let lines: String = (5..=29)
            .map(|index| format!("\n{indent}line {index}"))
            .collect();
        assert_eq!(
            recorded.printed,
            [format!("  ✗ b  build: error: builder failed{lines}")]
        );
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
                "  ✓ a",
                "  … b  switching",
                "  ✗ b  switch: switch-to-configuration failed",
            ]
        );
        assert_eq!(recorded.report.outcome(), Outcome::Failed);
    }

    // A recorded log: `a` converges and `b` never answers after its build; once the bound passes
    // with nothing heard, `b` is pending with what it waits for, and the exit is a success. Every
    // host running is a success too.
    #[test]
    fn a_host_that_never_answers_is_pending() {
        let mut recorded = Recorded::new();
        recorded.fold(
            vec![deploy(11, A, 10, Ok(2)), deploy(12, B, 10, Ok(2))],
            vec![status(13, A, 2, Ok(()))],
        );
        assert_eq!(recorded.report.outcome(), Outcome::Converging);
        let pending = recorded.report.pending();
        assert_eq!(
            pending
                .iter()
                .map(|(_, line)| plain(&recorded.table.line(line)))
                .collect::<Vec<_>>(),
            [format!(
                "  … b  built; no switch to {} reported",
                shown("b", 2)
            )]
        );
        recorded.fold(vec![], vec![status(14, B, 2, Ok(()))]);
        assert_eq!(recorded.report.outcome(), Outcome::Converged);
    }

    /// Returns a plan and an apply run as `apply` prints them for `layout`, without styles: the
    /// machines, `a` unchanged and `b` changed in its inputs and a guest's memory, against the
    /// apply of 09:00; the services of
    /// [`services::tests::esther`]; then each change's outcome, one failing, `b` switching and
    /// running, and the summary.
    fn applied(layout: Layout) -> String {
        use services::tests::{setting, verification, zone};
        let newest = record(9, PROCESS, declaration(&[("a", 1), ("b", 1)]));
        let changes = [
            "belmont 0.63.0 → 0.64.0",
            "nixpkgs e713fda → 0c1d2e3",
            "dev memory 12 → 14 GiB",
        ];
        let machines = Plan {
            changes: BTreeMap::from([(name("b"), changes.map(String::from).to_vec())]),
            ..plan(&[("a", 1), ("b", 2)], Against::Newest(Some(newest)))
        };
        let services = services::tests::esther();
        let mut printed = render(Some(Some(&machines)), Some(&services), &layout) + "\n";
        let table = services.table(&layout);
        let limited = "rate limited: 429: 971: Please wait and consider throttling your request \
                       speed";
        let outcomes = [
            (verification(), "created", "proxied: false, ttl: 3600"),
            (setting("always_use_https"), "updated", "value: on"),
            (setting("min_tls_version"), "failed", limited),
            (setting("ssl"), "updated", "value: strict"),
            (
                zone(provision::cloudflare::Kind::BotManagement),
                "updated",
                "ai_training: disallow, ai_user: only_on_ad_pages",
            ),
        ];
        let mut changes = Vec::new();
        for (resource, word, detail) in outcomes {
            let line = services::outcome(&resource, word, detail.to_owned());
            changes.push(line.mark);
            printed += &(table.line(&line) + "\n");
        }
        let hosts = machines.table(&layout);
        for progress in [Progress::Built, Progress::Running] {
            printed += &(hosts.line(&progressed(&name("b"), &progress)) + "\n");
        }
        let summary = Summary {
            failed: BTreeSet::new(),
            hosts: [Mark::Done].into_iter().collect(),
            changes: changes.into_iter().collect(),
        };
        plain(&format!("{printed}{summary}\n"))
    }

    /// Returns `lines`, each ended by a newline.
    fn joined(lines: &[&str]) -> String {
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

    /// A terminal `width` columns wide, twelve minutes after the apply of 09:00.
    fn terminal(width: usize) -> Layout {
        let now = "2026-11-18T09:12:00Z".parse().expect("a time");
        Layout(Some(layout::Terminal { width, now }))
    }

    // On an 80-column terminal the TXT record's long content is cut at the width; a change prints
    // a field per line under the detail column, a single field's change without its name; the
    // failure wraps its reason.
    #[test]
    fn a_run_on_an_80_column_terminal() {
        assert_eq!(
            applied(terminal(80)),
            joined(&[
                "machines  dev · 12 minutes ago",
                "  = a  26.11 (11111111)",
                "  ~ b  belmont 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3",
                "       dev memory 12 → 14 GiB (22222222)",
                "",
                "cloudflare · esther-research.org",
                "  + dns record TXT esther-research.org  content \"google-site-verification=NhmJ3…",
                "                                        proxied false · ttl 3600",
                "  ~ bot management                      ai_training  disabled → disallow",
                "                                        ai_user      disabled → only_on_ad_pages",
                "  ~ setting always_use_https            off → on",
                "  ~ setting min_tls_version             1.0 → 1.2",
                "  ~ setting ssl                         full → strict",
                "",
                "  1 host changes · 1 host unchanged · 1 resource new · 4 resources change",
                "  2 resources unchanged",
                "",
                "  ✓ dns record TXT esther-research.org",
                "  ✓ setting always_use_https",
                "  ✗ setting min_tls_version             rate limited: 429: 971: Please wait and",
                "                                        consider throttling your request speed",
                "  ✓ setting ssl",
                "  ✓ bot management",
                "  … b  switching",
                "  ✓ b",
                "✗ 1 change failed · 1 host running · 4 changes",
            ])
        );
    }

    // On a 120-column terminal the TXT record's content and the failure's reason fit on their
    // lines.
    #[test]
    fn a_run_on_a_120_column_terminal() {
        assert_eq!(
            applied(terminal(120)),
            joined(&[
                "machines  dev · 12 minutes ago",
                "  = a  26.11 (11111111)",
                "  ~ b  belmont 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3 · dev memory 12 → 14 GiB (22222222)",
                "",
                "cloudflare · esther-research.org",
                "  + dns record TXT esther-research.org  content \"google-site-verification=NhmJ3sOM0Ewtlb2F9DEd5v85qArUdsqt7BOJXXBYGGI\"",
                "                                        proxied false · ttl 3600",
                "  ~ bot management                      ai_training  disabled → disallow",
                "                                        ai_user      disabled → only_on_ad_pages",
                "  ~ setting always_use_https            off → on",
                "  ~ setting min_tls_version             1.0 → 1.2",
                "  ~ setting ssl                         full → strict",
                "",
                "  1 host changes · 1 host unchanged · 1 resource new · 4 resources change · 2 resources unchanged",
                "",
                "  ✓ dns record TXT esther-research.org",
                "  ✓ setting always_use_https",
                "  ✗ setting min_tls_version             rate limited: 429: 971: Please wait and consider throttling your request speed",
                "  ✓ setting ssl",
                "  ✓ bot management",
                "  … b  switching",
                "  ✓ b",
                "✗ 1 change failed · 1 host running · 4 changes",
            ])
        );
    }

    // To a pipe every value prints in full and the time in RFC 3339.
    #[test]
    fn a_run_to_a_pipe_prints_every_value() {
        assert_eq!(
            applied(Layout::default()),
            joined(&[
                "machines  dev · 2026-11-18T09:00:00Z",
                "  = a  26.11 (11111111)",
                "  ~ b  belmont 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3 · dev memory 12 → 14 GiB (22222222)",
                "",
                "cloudflare · esther-research.org",
                "  + dns record TXT esther-research.org  content \"google-site-verification=NhmJ3sOM0Ewtlb2F9DEd5v85qArUdsqt7BOJXXBYGGI\" · proxied false · ttl 3600",
                "  ~ bot management                      ai_training  disabled → disallow",
                "                                        ai_user      disabled → only_on_ad_pages",
                "  ~ setting always_use_https            off → on",
                "  ~ setting min_tls_version             1.0 → 1.2",
                "  ~ setting ssl                         full → strict",
                "",
                "  1 host changes · 1 host unchanged · 1 resource new · 4 resources change · 2 resources unchanged",
                "",
                "  ✓ dns record TXT esther-research.org",
                "  ✓ setting always_use_https",
                "  ✗ setting min_tls_version             rate limited: 429: 971: Please wait and consider throttling your request speed",
                "  ✓ setting ssl",
                "  ✓ bot management",
                "  … b  switching",
                "  ✓ b",
                "✗ 1 change failed · 1 host running · 4 changes",
            ])
        );
    }

    // A plan of no host and no service counts no changes.
    #[test]
    fn an_empty_plan_says_no_changes() {
        let machines = plan(&[], Against::Newest(None));
        let services = services::tests::empty();
        assert_eq!(
            plain(&render(
                Some(Some(&machines)),
                Some(&services),
                &terminal(80)
            )),
            "machines  dev\n\n  no changes\n"
        );
    }

    // A host's step is the first line of the newest diagnostic of its builder while it builds,
    // and of its own once built, each store path named by its name.
    #[test]
    fn a_hosts_step_is_its_newest_diagnostic() {
        let mut recorded = Recorded::new();
        let diagnostic = |offset, author, message: &str| {
            let diagnostic = Diagnostic {
                unit: "belmont.service".into(),
                priority: protocol::Priority::Informational,
                time: "2026-11-18T09:00:00Z".parse().expect("a time"),
                message: message.into(),
            };
            record(offset, author, diagnostic)
        };
        for (offset, author, message) in [
            (
                11,
                A,
                "building '/nix/store/7ivs6pay5p8878wmv7m9y1qxlap9jxxx-belmont-0.64.0.drv'",
            ),
            (12, B, "switching\nto a"),
        ] {
            let record = diagnostic(offset, author, message);
            recorded
                .diagnostics
                .entry(record.author)
                .or_default()
                .push(record);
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
        let (_deploys, deploys) = watch::channel(Deploys::default());
        let (_statuses, statuses) = watch::channel(recorded.statuses.clone());
        let (logged, diagnostics) = watch::channel(Diagnostics::new());
        let folds = Folds {
            declarations,
            deploys,
            statuses,
            diagnostics,
        };
        let started = Instant::now();
        let logging = tokio::spawn(async move {
            tokio::time::sleep(QUIET / 2).await;
            let diagnostic = Diagnostic {
                unit: "belmont.service".into(),
                priority: protocol::Priority::Informational,
                time: "2026-11-18T09:00:00Z".parse().expect("a time"),
                message: "building".into(),
            };
            logged.send_modify(|held| {
                held.entry(A.parse().expect("an endpoint id"))
                    .or_default()
                    .push(record(11, A, diagnostic));
            });
            loop {
                tokio::time::sleep(QUIET / 2).await;
                logged.send_modify(|_| {});
            }
        });
        let mut report = recorded.report;
        let live = Live::new(&Layout::default());
        let followed = follow(&mut report, &live, recorded.table, folds);
        let outcome = tokio::time::timeout(QUIET * 4, followed).await;
        logging.abort();
        assert_eq!(
            outcome.expect("the bound ends it").expect("an outcome"),
            Some(Outcome::Converging)
        );
        assert_eq!(started.elapsed(), QUIET / 2 + QUIET);
    }

    /// Copies the directory `from` into `to`.
    fn copy(from: &Path, to: &Path) {
        for entry in fs_err::read_dir(from).expect("a directory") {
            let entry = entry.expect("an entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("a type").is_dir() {
                fs_err::create_dir_all(&target).expect("a directory");
                copy(&entry.path(), &target);
            } else {
                fs_err::copy(entry.path(), &target).expect("a copy");
            }
        }
    }

    // An infrastructure directory that declares no cluster has an empty machines section: `plan`
    // and `apply` plan the services alone and succeed; a provider they cannot read fails the
    // run.
    #[tokio::test]
    async fn no_cluster_declared_is_an_empty_machines_section() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        fs_err::create_dir_all(infrastructure.path().join("services")).expect("services/");
        let seed = infrastructure.path().join("seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&seed, hex).expect("the known-answer seed");
        let settings = Settings {
            directory: Some(infrastructure.path().to_owned()),
            cluster: None,
            seed: Some(seed),
        };
        for verb in [Verb::Plan, Verb::Apply] {
            let code = run(&settings, verb).await.expect("a run");
            assert_eq!(code, ExitCode::SUCCESS, "{verb:?}");
        }
        let zone = infrastructure.path().join("services/cloudflare/012.dev");
        fs_err::create_dir_all(&zone).expect("an account");
        fs_err::write(zone.join("default.toml"), "").expect("its settings");
        let code = run(&settings, Verb::Apply).await.expect("a run");
        assert_eq!(code, ExitCode::FAILURE);
    }

    // A belmont built outside the flake has no locked reference for the cluster's flake: the
    // machines section refuses before anything is evaluated and writes neither flake.nix nor
    // cluster.lock, the services section runs, and the run fails.
    #[tokio::test]
    async fn a_belmont_without_a_locked_reference_refuses_and_writes_nothing() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dir = infrastructure.path().join("clusters/dev");
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/declaration/tests/fixture");
        copy(&fixture, infrastructure.path());
        let locked = fs_err::read_to_string(dir.join("cluster.lock")).expect("the fixture's lock");
        let seed = infrastructure.path().join("seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&seed, hex).expect("the known-answer seed");
        let settings = Settings {
            directory: Some(infrastructure.path().to_owned()),
            cluster: None,
            seed: Some(seed),
        };
        let root = settings.root().expect("the seed");
        let declared = settings
            .declared(infrastructure.path())
            .expect("one cluster");
        let opened = open(declared.as_ref(), &root).await;
        let Err(refused) = opened.map(|opened| opened.is_some()) else {
            panic!("no locked reference");
        };
        assert!(
            format!("{refused:#}").contains("no locked reference"),
            "{refused:#}"
        );
        let code = run(&settings, Verb::Plan).await.expect("a run");
        assert_eq!(code, ExitCode::FAILURE);
        assert!(!dir.join("flake.nix").exists());
        assert_eq!(
            fs_err::read_to_string(dir.join("cluster.lock")).expect("the lock"),
            locked
        );
    }
}
