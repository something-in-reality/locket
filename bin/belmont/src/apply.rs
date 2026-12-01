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
//!   derivation and adds the derivation's closure to a store in memory, and on a Mac the system
//!   of the darwin host the Mac is ([`Mac::find`]). The plan prints one line per host against the
//!   newest `Declaration` the log holds, each guest of the Mac whose disk is absent as new, and
//!   the Mac's against the system it runs. `plan` ends there.
//! - [`Plan::ask`] → [`Answers`]: whether the Mac is the one darwin host its name does not name;
//!   a declined or unasked question leaves the machines as they are. An `Answers` owns the plan
//!   it answers, and [`Plan::ask`] alone makes one.
//! - [`Answers::publish`], through the [`Context`]: the effects. It makes the Mac its host
//!   ([`Mac::switch`]), brings up each absent guest ([`bootstrap::guests`]), and reads the log
//!   again when it did not answer the plan, as on a first run, whose log lives in a guest yet to
//!   exist. Then it serves the closures and appends a `Declaration` conditional on the one the
//!   plan read; an error before the append says nothing was appended. Then it waits until an
//!   object host holds every closure the record names, and follows the `deploy`, `status` and
//!   `diagnostic` topics, printing each change of a host's [`Progress`] until every host it
//!   waits for runs its system or has failed, or until nothing has been heard for [`QUIET`]. A
//!   failed build's line holds nix's error from its `Deploy`, the failed derivations and the
//!   lines that carry why, then the last lines its builder forwarded before the `Deploy`. It
//!   waits for each host the plan names changed or new, and each unchanged host that runs
//!   another system than its own as the plan is read; a diagnostic from one of them or from its
//!   builder is heard.
//!
//! Standard output holds each section's heading, one line per host, resource and event,
//! `<subject> <word> <detail>` in columns, and the section's count; standard error holds what
//! the run does between them. A system is written by its short store path.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anstream::{eprintln, print, println};
use anyhow::{Context as _, Result, anyhow, bail};
use declaration::CLUSTERS;
use futures_util::future::{join_all, select_ok, try_join_all};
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

use crate::bootstrap::{self, Seeding};
use crate::cluster::{Cluster, warn_skipped};
use crate::columns::Columns;
use crate::darwin::{self, Mac};
use crate::locked;
use crate::settings::{self, Settings};
use crate::style::{Heading, Word};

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
/// sections, the services last so their plan is read just before it is answered, prints them,
/// and under [`Verb::Apply`] asks and publishes each. An infrastructure directory that declares
/// no cluster has an empty machines section. Returns the run's exit code: a failure unless both
/// sections succeed.
///
/// # Errors
///
/// The infrastructure directory or the cluster failing to be found, and the root seed failing
/// to read or create, which both sections need.
pub(crate) async fn run(settings: &Settings, verb: Verb) -> Result<ExitCode> {
    let infrastructure = settings.infrastructure()?;
    let declared = settings.declared(&infrastructure)?;
    let written = declared
        .as_ref()
        .map(|(_, dir)| (dir.clone(), written(dir)));
    let root = bootstrap::root(settings, declared.as_ref(), verb.into())?;
    let services = || Services::plan(&infrastructure, &root);
    let (cluster, belmont, mut daemon) = match open(declared.as_ref(), &root).await {
        Ok(Some(opened)) => opened,
        Ok(None) => return Ok(sections(Ok(None), services().await, &written, verb).await),
        Err(error) => return Ok(sections(Err(error), services().await, &written, verb).await),
    };
    let applied = cluster.close_after(async {
        let flake = build::Flake::new(
            &mut daemon,
            &cluster.declaration,
            &infrastructure,
            &belmont,
        )
        .await
        .context(
            "locking the cluster's flake and adding it and the infrastructure directory to the store",
        );
        let flake = match flake {
            Ok(flake) => flake,
            Err(error) => return sections(Err(error), services().await, &written, verb).await,
        };
        let machines = Context::new(&cluster, &flake, &root, &mut daemon)
            .await
            .context("nothing was appended");
        sections(machines.map(Some), services().await, &written, verb).await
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
        .context("connecting to the local nix daemon")?;
    let cluster = Cluster::new(declaration, root).await?;
    Ok(Some((cluster, belmont, daemon)))
}

/// Returns `result`'s value, or reports its error as `section`'s and sets `failed`.
fn reported<T>(section: &str, result: Result<T>, failed: &mut bool) -> Option<T> {
    result
        .inspect_err(|error| {
            eprintln!("belmont: {section}: {error:#}");
            *failed = true;
        })
        .ok()
}

/// Prints the plans of `machines`, `None` when no cluster is declared, and `services`, each its
/// section's or why it has none. Under [`Verb::Plan`], prints each question `apply` would ask,
/// and names each file of [`WRITTEN`] that differs from `written`, the cluster's directory with
/// the files before the run. Under [`Verb::Apply`], asks each section's questions and publishes
/// the services, then the machines. A failure of one section is reported and the other runs on.
/// Returns the run's exit code: the machines' when it is a failure, as an interrupt's, and
/// otherwise a failure when either section failed.
async fn sections(
    machines: Result<Option<(Plan, Context<'_>)>>,
    services: Result<Services>,
    written: &Option<(PathBuf, [Option<Vec<u8>>; 3])>,
    verb: Verb,
) -> ExitCode {
    let mut failed = false;
    let machines = reported("machines", machines, &mut failed);
    let services = reported("services", services, &mut failed);
    if let Some(None) = machines {
        println!("{}  no cluster in {CLUSTERS}/", Heading("machines"));
    }
    let machines = machines.flatten();
    if let Some((plan, _)) = &machines {
        print!("{plan}");
    }
    if let Some(services) = &services {
        print!("{services}");
        failed |= services.unread();
    }
    if verb == Verb::Plan {
        let questions = machines
            .iter()
            .filter_map(|(plan, _)| plan.question())
            .chain(services.iter().flat_map(Services::questions));
        for question in questions {
            println!("apply asks: {question}");
        }
        if let Some(line) = written
            .as_ref()
            .and_then(|(dir, before)| wrote(before, &self::written(dir)))
        {
            eprintln!("{line}");
        }
        return if failed {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
    }
    let machines = machines.and_then(|(plan, context)| {
        reported("machines", plan.ask(), &mut failed)
            .flatten()
            .map(|answers| (answers, context))
    });
    let services = services.and_then(|services| reported("services", services.ask(), &mut failed));
    if let Some(services) = services {
        reported("services", services.publish().await, &mut failed);
    }
    let code = match machines {
        Some((answers, context)) => {
            reported("machines", answers.publish(context).await, &mut failed)
        }
        None => None,
    };
    match code {
        Some(code) if code != ExitCode::SUCCESS => code,
        _ if failed => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    }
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
/// creates. Its `Display` is the plan's lines on standard output; [`Plan::header`] is its line on
/// standard error.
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
}

impl Plan {
    /// Returns the line of each host: each NixOS host's against the newest `Declaration`, each
    /// guest this Mac creates as new, and this Mac's against the system it runs.
    fn hosts(&self) -> Vec<(Name, Change, String)> {
        let newest = self.against.newest().map(|newest| &newest.payload);
        let hosts = self
            .record
            .plan(newest)
            .into_iter()
            .map(|(host, _, change, system)| {
                if self.guests.contains(&host) {
                    let system = format!("{}, a guest this Mac creates", short(&system));
                    (host, Change::New, system)
                } else {
                    (host, change, short(&system))
                }
            });
        let mac = self
            .mac
            .iter()
            .map(|(host, change, system)| (host.clone(), *change, short(system)));
        hosts.chain(mac).collect()
    }

    /// Returns the columns of every line the section prints: its hosts'.
    fn columns(&self) -> Columns {
        let hosts = self.hosts();
        columns(hosts.iter().map(|(host, ..)| host.as_str()))
    }

    /// Returns the section's heading: the cluster, and what the plan is read against.
    fn heading(&self) -> String {
        let against = match &self.against {
            Against::Nothing => format!(
                "against nothing: the log's host {} did not answer within {} s, so every host is \
                 shown as new",
                self.log,
                log::ANSWER.as_secs()
            ),
            Against::Newest(None) => String::from("against no declaration: the log holds none"),
            Against::Newest(Some(newest)) => format!(
                "against declaration {} of {:.0}",
                newest.offset, newest.time
            ),
        };
        format!(
            "{}  cluster {}, {against}",
            Heading("machines"),
            self.cluster
        )
    }

    /// Returns the section's closing line: how many hosts are new, change, are removed and are
    /// unchanged.
    fn count(&self) -> String {
        let hosts = self.hosts();
        let count = |of: Change| hosts.iter().filter(|(_, change, _)| *change == of).count();
        format!(
            "{} new, {} change, {} removed, {} unchanged",
            count(Change::New),
            count(Change::Changes),
            count(Change::Removed),
            count(Change::Unchanged),
        )
    }
}

impl Display for Plan {
    /// Writes the section: its heading, each host's line in columns, and its count.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(formatter, "{}", self.heading())?;
        let columns = self.columns();
        for (host, change, system) in self.hosts() {
            writeln!(formatter, "{}", line(&columns, &host, change, system))?;
        }
        writeln!(formatter, "{}", self.count())
    }
}

/// What the machines section acts through once its plan is answered: the cluster and its log,
/// the flake, the root seed, the local nix daemon, the closures held in memory, this Mac
/// with its system's derivation, and the log's folds when the log answered the plan.
struct Context<'a> {
    cluster: &'a Cluster,
    flake: &'a build::Flake<'a>,
    root: &'a Seed<Root>,
    daemon: &'a mut Daemon,
    store: Store,
    held: Vec<TempTag>,
    mac: Option<(Mac<'a>, Derivation<System>)>,
    log: Log,
    folded: Option<Folded>,
}

impl<'a> Context<'a> {
    /// Evaluates every host of `cluster` through `flake` and `daemon` and adds its closure
    /// to a store in memory, finds this Mac and its guests whose disk is absent, and folds the
    /// log; returns the plan decided and what acting on it takes.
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
        let mut builds = BTreeMap::new();
        let mut held = Vec::new();
        let ids = declaration.topology().hosts();
        for (host, &id) in ids {
            let evaluating = || format!("evaluating host `{host}`");
            let declared = declaration.host(host)?;
            let derivation = flake.system(declared).await.with_context(evaluating)?;
            let builder = build::builder(declaration, declared).map(|builder| ids[builder.name()]);
            let (build, tag) = add(&store, derivation, builder, daemon)
                .await
                .with_context(evaluating)?;
            builds.insert(id, build);
            held.push(tag);
        }
        let record = Declaration::new(declaration.topology().clone(), builds)?;
        let nodename = darwin::nodename();
        let mac = match Mac::find(declaration, root, &nodename) {
            Some(mac) => {
                let derivation = mac.system(flake).await?;
                Some((mac, derivation))
            }
            None => None,
        };
        if mac.is_none() && cfg!(target_os = "macos") {
            eprintln!(
                "this Mac's host name `{nodename}` names no declared host, and the cluster \
                 declares other than one darwin host to take it for"
            );
        }
        let guests = mac
            .iter()
            .flat_map(|(mac, _)| mac.guests())
            .filter(|guest| !build::disk(guest.name()).exists())
            .map(|guest| guest.name().clone())
            .collect();

        let (log, log_host) = cluster.log();
        let folded = fold(&log).await.ok();
        if folded.is_some() {
            warn_skipped(&log, format!("the log's host `{log_host}`")).await?;
        }
        let against = match &folded {
            Some((declarations, ..)) => Against::Newest(declarations.borrow().clone()),
            None => Against::Nothing,
        };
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
        };
        let context = Context {
            cluster,
            flake,
            root,
            daemon,
            store,
            held,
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
    /// waits until an object host holds its closures, follows the cluster, and returns the
    /// section's exit code.
    ///
    /// # Errors
    ///
    /// Any step before the append, with nothing appended; the append refused; and, with the
    /// declaration standing, no object host taking the closures.
    async fn publish(self, context: Context<'_>) -> Result<ExitCode> {
        let plan = self.into_plan();
        let columns = plan.columns();
        let log_host = format!("the log's host `{}`", plan.log);
        let Context {
            cluster,
            flake,
            root,
            daemon,
            store,
            held,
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
                match mac.switch(derivation, daemon).await {
                    Ok(system) => {
                        let system = short(&system);
                        println!("{}", line(&columns, host.name(), Progress::Running, system));
                    }
                    Err(error) => {
                        let failure = Progress::Failed(Failure::Switch(format!("{error:#}")));
                        let system = short(&System::from(derivation));
                        println!("{}", line(&columns, host.name(), failure, system));
                        return Err(error);
                    }
                }
                let guests = guests
                    .iter()
                    .map(|guest| cluster.declaration.host(guest))
                    .collect::<Result<Vec<_>, _>>()?;
                bootstrap::guests(cluster, flake, root, host, &guests, daemon).await?;
            }
            let folded = match folded {
                Some(folded) => folded,
                None => {
                    let folded = fold(&log).await.context(log_host.clone())?;
                    warn_skipped(&log, &log_host).await?;
                    folded
                }
            };
            let object_hosts = reachable(cluster).await?;
            Ok::<_, anyhow::Error>((folded, object_hosts))
        }
        .await
        .context("nothing was appended")?;

        let waiting: Vec<_> = plan
            .iter()
            .filter(|(_, id, change, system)| statuses.borrow().awaits(*id, *change, system))
            .map(|(host, id, _, system)| (host.clone(), *id, system.clone()))
            .collect();

        let authors: BTreeSet<EndpointId> = waiting
            .iter()
            .flat_map(|(_, id, _)| record.heard(*id))
            .map(EndpointId::from)
            .collect();

        let router = Router::builder(cluster.endpoint().clone())
            .accept(object::ALPN, store.clone())
            .spawn();
        let builds = record.builds().values();
        let closures: BTreeSet<Closure> = builds.map(|build| build.closure).collect();
        let planned = newest.map(|newest| newest.offset);
        let mut writer = log.writer().after(planned);
        let appended = writer.append(&record).await.map_err(|error| match error {
            log::Error::Conflict { found, .. } => anyhow!(
                "the log holds declaration {found}, appended since this plan read {}; run \
                 `belmont apply` again to plan against it",
                planned.map_or_else(|| String::from("none"), |offset| offset.to_string())
            )
            .context("nothing was appended"),
            error if error.is_timeout() => anyhow::Error::from(error).context(format!(
                "{log_host}: the log may hold the declaration; `belmont read declaration` shows it"
            )),
            error => anyhow::Error::from(error).context("nothing was appended"),
        })?;
        eprintln!("appended declaration {appended}");

        let object_host = hold(&store, &object_hosts, &closures)
            .await
            .with_context(|| format!("declaration {appended} stands"))?;
        eprintln!(
            "object host `{object_host}` holds the {} closures",
            closures.len()
        );

        let deploys = log.fold(Deploys::insert).await.context(log_host.clone())?;
        let insert = move |diagnostics: &mut Diagnostics, record: Record<Diagnostic>| {
            if authors.contains(&record.author) {
                diagnostics.entry(record.author).or_default().push(record);
            }
        };
        let diagnostics = log
            .after(appended)
            .fold(insert)
            .await
            .context(log_host.clone())?;
        let mut report = Report::new(appended, waiting.into_iter());
        let folds = Folds {
            declarations,
            deploys,
            statuses: statuses.clone(),
            diagnostics,
        };
        let outcome = follow(&mut report, &columns, folds).await?;
        drop(held);
        router.shutdown().await.ok();
        Ok(match outcome {
            None => ExitCode::from(INTERRUPTED),
            Some(Outcome::Failed) => ExitCode::FAILURE,
            Some(_) => ExitCode::SUCCESS,
        })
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

/// Returns the columns of the lines `apply` prints on standard output, a subject, a word and a
/// detail: the subject's as wide as the longest of `subjects`, hosts and resources, the word's
/// as wide as [`WORD`].
fn columns<'a>(subjects: impl Iterator<Item = &'a str>) -> Columns {
    Columns::fit(subjects.map(|subject| [subject, WORD]))
}

/// The longest word of a line.
const WORD: &str = "undeclared";

/// Returns the line of `subject`, a host or a resource, of `word`, in its colour, and `detail` in
/// `columns`.
fn line(
    columns: &Columns,
    subject: &(impl AsRef<str> + ?Sized),
    word: impl Display,
    detail: impl Display,
) -> String {
    columns.line([
        subject.as_ref(),
        &Word(word).to_string(),
        &detail.to_string(),
    ])
}

/// Returns `system` by its short store path.
fn short(system: &System) -> String {
    system.store_path().short().to_string()
}

/// What `apply` waits for once it has appended: the declaration's offset, and each host whose
/// system changes, with its id, its system and the progress last printed.
#[derive(Debug)]
struct Report {
    declaration: Offset,
    hosts: BTreeMap<Name, (Id<Host>, System, Progress)>,
}

impl Report {
    /// Returns the report of the declaration at `declaration` over `hosts`, each pending.
    fn new(declaration: Offset, hosts: impl Iterator<Item = (Name, Id<Host>, System)>) -> Report {
        Report {
            declaration,
            hosts: hosts
                .map(|(host, id, system)| (host, (id, system, Progress::Pending)))
                .collect(),
        }
    }

    /// Reads each host's progress from the folds and `declaration`, the newest `Declaration`,
    /// and returns each host whose progress changed, with its line's detail. Progress is read
    /// once the declaration fold holds the report's declaration. A failed build's detail holds
    /// the build's log from `diagnostics`.
    fn update(
        &mut self,
        declaration: Option<&Record<Declaration>>,
        deploys: &Deploys,
        statuses: &Statuses,
        diagnostics: &Diagnostics,
    ) -> Vec<(Name, Progress, String)> {
        let Some(declaration) = declaration.filter(|newest| newest.offset == self.declaration)
        else {
            return Vec::new();
        };
        let folds = protocol::Folds::new(declaration, deploys, statuses);
        let mut changed = Vec::new();
        for (host, (id, system, printed)) in &mut self.hosts {
            if printed.is_final() {
                continue;
            }
            let Some(progress) = folds.progress(*id) else {
                continue;
            };
            let deploy = folds.deploy(*id);
            if progress != *printed {
                let detail = match (&progress, deploy) {
                    (Progress::Failed(failure @ Failure::Build(_)), Some(deploy)) => {
                        std::iter::once(failure.to_string())
                            .chain(build_log(diagnostics, deploy))
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                    (Progress::Failed(failure), _) => failure.to_string(),
                    _ => short(system),
                };
                changed.push((host.clone(), progress.clone(), detail));
                *printed = progress;
            }
        }
        changed
    }

    /// Returns each host still on its way, with the detail of its line once [`QUIET`] passes.
    fn pending(&self) -> Vec<(Name, String)> {
        self.hosts
            .iter()
            .filter(|(_, (.., progress))| !progress.is_final())
            .map(|(host, (_, system, progress))| {
                let system = short(system);
                let detail = match progress {
                    Progress::Built => format!("built; no switch to {system} reported"),
                    _ => format!("no build of {system} reported"),
                };
                (host.clone(), detail)
            })
            .collect()
    }

    /// Returns how the report's hosts stand together.
    fn outcome(&self) -> Outcome {
        self.hosts.values().map(|(.., progress)| progress).collect()
    }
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

/// Follows the folds and prints each change of `report`'s hosts, until every host is running or
/// failed, a newer declaration supersedes the report's, [`QUIET`] passes with nothing heard, or
/// an interrupt comes. Returns how the report's hosts then stand, or `None` after an interrupt.
async fn follow(report: &mut Report, columns: &Columns, folds: Folds) -> Result<Option<Outcome>> {
    let Folds {
        mut declarations,
        mut deploys,
        mut statuses,
        mut diagnostics,
    } = folds;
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
        let mut stdout = anstream::stdout().lock();
        for (host, progress, detail) in changed {
            writeln!(stdout, "{}", line(columns, &host, progress, detail))?;
        }
        drop(stdout);
        let outcome = report.outcome();
        if outcome != Outcome::Converging {
            match outcome {
                Outcome::Converged => eprintln!("every host that changes runs its system"),
                _ => eprintln!(
                    "declaration {} stands; each host that did not fail converges to it",
                    report.declaration
                ),
            }
            return Ok(Some(outcome));
        }
        let superseded = declarations
            .borrow_and_update()
            .as_ref()
            .map(|newest| newest.offset)
            .filter(|newest| *newest > report.declaration);
        if let Some(newer) = superseded {
            eprintln!(
                "declaration {newer} supersedes declaration {}; the cluster converges to it",
                report.declaration
            );
            return Ok(Some(outcome));
        }
        let ended = || anyhow!("the log ended a fold");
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
                let mut stdout = anstream::stdout().lock();
                for (host, detail) in report.pending() {
                    writeln!(stdout, "{}", line(columns, &host, Progress::Pending, detail))?;
                }
                eprintln!(
                    "nothing heard for {} s; the cluster keeps converging to declaration {}, \
                     and `belmont status` shows each host",
                    QUIET.as_secs(),
                    report.declaration
                );
                return Ok(Some(Outcome::Converging));
            }
            interrupted = &mut interrupt => {
                interrupted.context("listening for an interrupt")?;
                eprintln!(
                    "interrupted; the cluster keeps converging to declaration {}, and `belmont \
                     status` shows each host",
                    report.declaration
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
        .with_context(|| format!("adding the closure of {}", derivation.drv_path()))?;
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
                .with_context(|| format!("object host `{name}`"))?;
            Ok::<_, anyhow::Error>(name.clone())
        })
    });
    tokio::time::timeout(HOLD, select_ok(observed))
        .await
        .map_err(|_| {
            anyhow!(
                "no object host took its closures within {} s",
                HOLD.as_secs()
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
        let host = format!("object host `{name}`");
        let connecting = cluster.endpoint().connect(id, object::ALPN);
        let connected = match tokio::time::timeout(log::ANSWER, connecting).await {
            Ok(connected) => connected.with_context(|| host.clone()),
            Err(_) => Err(anyhow!(
                "{host} did not answer within {} s",
                log::ANSWER.as_secs()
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
        bail!("no object host answered: {}", refusals.join("; "));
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
        }
    }

    /// Returns `text` without its ANSI styles.
    fn plain(text: &str) -> String {
        anstream::adapter::strip_str(text).to_string()
    }

    /// Returns `plan` as `plan` prints it, without its styles: its lines.
    fn printed(plan: &Plan) -> Vec<String> {
        plain(&plan.to_string())
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The short store path of `host`'s system at `version`.
    fn shown(host: &str, version: u8) -> String {
        short(&system(host, version))
    }

    // Against a recorded declaration of `a`, `b` and `old`, a declaration that keeps `a`, changes
    // `b`, adds `client` and drops `old` plans a heading, one line of each word, in the order of
    // the hosts' names, each naming the system by its short path, and the count; against no
    // declaration every host is new.
    #[test]
    fn plan_is_one_line_per_host_against_the_logs_declaration() {
        let newest = record(9, PROCESS, declaration(&[("a", 1), ("b", 1), ("old", 1)]));
        let time = format!("{:.0}", newest.time);
        let declared = [("a", 1), ("b", 2), ("client", 1)];
        let against = Against::Newest(Some(newest));
        assert_eq!(
            printed(&plan(&declared, against)),
            [
                format!("machines  cluster dev, against declaration 9 of {time}"),
                format!("a       unchanged   {}", shown("a", 1)),
                format!("b       changes     {}", shown("b", 2)),
                format!("client  new         {}", shown("client", 1)),
                format!("old     removed     {}", shown("old", 1)),
                String::from("1 new, 1 change, 1 removed, 1 unchanged"),
            ]
        );
        assert_eq!(
            printed(&plan(&declared[..1], Against::Newest(None))),
            [
                String::from("machines  cluster dev, against no declaration: the log holds none"),
                format!("a  new         {}", shown("a", 1)),
                String::from("1 new, 0 change, 0 removed, 0 unchanged"),
            ]
        );
        assert_eq!(
            shown("a", 1),
            format!("nixos-system-a-26.11 ({})", "1".repeat(8))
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
                    "machines  cluster dev, against nothing: the log's host a did not answer \
                     within 30 s, so every host is shown as new"
                ),
                format!(
                    "a       new         {}, a guest this Mac creates",
                    shown("a", 1)
                ),
                format!("laptop  new         {}", shown("laptop", 1)),
                String::from("2 new, 0 change, 0 removed, 0 unchanged"),
            ]
        );
        assert_eq!(first.confirms(), Some(("studio.local", &laptop)));
        assert_eq!(
            first.question().as_deref(),
            Some(
                "take this Mac, studio.local, for host laptop, with its system, secrets and \
                 guests"
            )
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
                format!("a       new         {}", shown("a", 1)),
                format!("laptop  unchanged   {}", shown("laptop", 1)),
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
        columns: Columns,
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
                [("a", A), ("b", B)].map(|(host, text)| (name(host), id(text), system(host, 2)));
            Recorded {
                declaration: record(10, PROCESS, declaration(&[("a", 2), ("b", 2)])),
                report: Report::new(Offset::from(10), hosts.into_iter()),
                columns: columns(["a", "b"].into_iter()),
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
            for (host, progress, detail) in self.report.update(
                declaration,
                &self.deploys,
                &self.statuses,
                &self.diagnostics,
            ) {
                self.printed
                    .push(plain(&line(&self.columns, &host, progress, detail)));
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
                format!("a  built       {}", shown("a", 2)),
                format!("a  running     {}", shown("a", 2)),
                String::from(
                    "b  failed      build: error: builder failed\n               exit code 1"
                ),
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
        let indent = " ".repeat(15);
        let lines: String = (5..=29)
            .map(|index| format!("\n{indent}line {index}"))
            .collect();
        assert_eq!(
            recorded.printed,
            [format!(
                "b  failed      build: error: builder failed{lines}"
            )]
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
                format!("a  running     {}", shown("a", 2)),
                format!("b  built       {}", shown("b", 2)),
                String::from("b  failed      switch: switch-to-configuration failed"),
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
                .map(|(host, detail)| {
                    plain(&line(&recorded.columns, host, Progress::Pending, detail))
                })
                .collect::<Vec<_>>(),
            [format!(
                "b  pending     built; no switch to {} reported",
                shown("b", 2)
            )]
        );
        recorded.fold(vec![], vec![status(14, B, 2, Ok(()))]);
        assert_eq!(recorded.report.outcome(), Outcome::Converged);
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
        let followed = follow(&mut report, &recorded.columns, folds);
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
