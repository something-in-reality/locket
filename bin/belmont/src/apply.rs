//! `belmont apply [--update [<name>...]] [--dry-run]`: plan, publish, and report each build and
//! switch, in three steps, each a type consumed to make the next, so publishing an unasked plan
//! cannot be written.
//!
//! - [`Context::new`] → [`Plan`] and [`Context`]: what was decided, and what acting on it
//!   takes; nothing changed. It reads the root seed, or creates it for a cluster yet to be locked
//!   ([`bootstrap::root`]); opens the declaration, with the cluster's flake locked, this belmont
//!   its belmont and the inputs `--update` names locked again; evaluates the system of every host
//!   of the cluster to its derivation and adds the derivation's closure to a store in memory, and
//!   on a Mac the system of the darwin host the Mac is ([`Mac::find`]). The plan prints one line
//!   per host against the newest `Declaration` the log holds, each guest of the Mac whose disk is
//!   absent as new, and the Mac's against the system it runs. A dry run ends there.
//! - [`Plan::ask`] → [`Answers`]: every question asked once, whether the Mac is the one darwin
//!   host its name does not name and what the provider changes adopt, delete and settle; a
//!   declined one ends the run with nothing changed. An `Answers` owns the plan it answers, and
//!   [`Plan::ask`] alone makes one.
//! - [`Answers::publish`], through the [`Context`]: the effects. It makes the Mac its host
//!   ([`Mac::switch`]), brings up each absent guest ([`bootstrap::guests`]), and reads the log
//!   again when it did not answer the plan, as on a first run, whose log lives in a guest yet to
//!   exist. Then it serves the closures and appends a `Declaration` conditional on the one the
//!   plan read; an error before the append says nothing was appended. Then it waits until an
//!   object host holds every closure the record names, makes the provider changes, and follows
//!   the `deploy`, `status` and `diagnostic` topics, printing each change of a host's
//!   [`Progress`] until every host it waits for runs its system or has failed, or until nothing
//!   has been heard for [`QUIET`]. A failed build's line holds the last lines its builder
//!   forwarded before the build's `Deploy`. It waits for each host the plan names changed or new,
//!   and each unchanged host that runs another system than its own as the plan is read; a
//!   diagnostic from one of them or from its builder is heard.
//!
//! Standard output holds one line per host and event, `<host> <word> <detail>` in columns, so a
//! program reads it with `awk`; standard error holds what the run does between them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use build::Update;
use futures_util::future::{join_all, select_ok, try_join_all};
use identity::{EndpointId, Format as _, Host, Id, Name, Root, Seed};
use iroh::protocol::Router;
use iroh_blobs::api::TempTag;
use log::{Log, Offset, Record};
use nix::{Daemon, Derivation, System};
use object::Store;
use protocol::{
    Build, Change, Closure, Declaration, Declarations, Deploy, Deploys, Diagnostic, Failure,
    Outcome, Progress, Statuses,
};
use provision::{Accounts, Entry, Event, Provision, Provisions};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use crate::bootstrap;
use crate::cluster::{Cluster, warn_skipped};
use crate::columns::Columns;
use crate::darwin::{self, Mac};
use crate::locked;
use crate::settings::Settings;

mod answers;

use answers::Answers;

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

/// What `apply` is told beside the declaration: the inputs it locks again, whether it stops at
/// the plan, the resources whose deletion it agrees to without a terminal to ask at, as the plan
/// prints them, and the hosts whose instance it replaces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) update: Update,
    pub(crate) dry_run: bool,
    pub(crate) delete: BTreeSet<String>,
    pub(crate) replace: BTreeSet<Name>,
}

/// Applies the declaration `settings` names: plans, and unless `options` names a dry run, asks,
/// publishes, makes the provider changes, and reports.
pub(crate) async fn run(settings: &Settings, options: Options) -> Result<ExitCode> {
    let Options {
        update,
        dry_run,
        delete,
        replace,
    } = options;
    let root = bootstrap::root(settings)?;
    let declaration = settings.declaration(&root)?;
    let belmont = locked::belmont(declaration.belmont())?;
    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let cluster = Cluster::new(declaration, &root).await?;
    cluster
        .close_after(async {
            let composition = build::Cluster::new(
                &mut daemon,
                &cluster.declaration,
                &settings.infra,
                &belmont,
                &update,
            )
            .await
            .context(
                "locking the cluster's flake and adding it and the infra directory to the nix \
                 store",
            )?;
            let (plan, context) =
                Context::new(&cluster, &composition, &root, &replace, &mut daemon)
                    .await
                    .context("nothing was appended")?;
            eprintln!("{}", plan.header());
            write!(io::stdout().lock(), "{plan}")?;
            if let Some(count) = plan.count() {
                eprintln!("{count}");
            }
            if dry_run {
                eprintln!("dry run: nothing changed");
                return Ok(ExitCode::SUCCESS);
            }
            plan.ask(&delete)?.publish(context, &mut daemon).await
        })
        .await
}

/// The folds of the log a plan reads: the newest `Declaration`, each host's status, and what the
/// cluster owns at the providers.
type Folded = (
    Declarations,
    watch::Receiver<Statuses>,
    watch::Receiver<Provisions>,
);

/// Folds the topics of [`Folded`] from `log`.
async fn fold(log: &Log) -> log::Result<Folded> {
    let declarations = log.fold(Declaration::newest).await?;
    let statuses = log.fold(Statuses::insert).await?;
    let provisions = log.fold(Provisions::insert).await?;
    Ok((declarations, statuses, provisions))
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

/// What `apply` decided before it changes anything: the `Declaration` it appends and what it is
/// read against, this Mac's darwin host and its change, the guests this Mac creates, and the
/// provider changes. Its `Display` is the plan's lines on standard output; [`Plan::header`] and
/// [`Plan::count`] are its lines on standard error.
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
    resources: Vec<Entry>,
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
                    let system = format!("{system} (a guest this Mac creates)");
                    (host, Change::New, system)
                } else {
                    (host, change, system.to_string())
                }
            });
        let mac = self
            .mac
            .iter()
            .map(|(host, change, system)| (host.clone(), *change, system.to_string()));
        hosts.chain(mac).collect()
    }

    /// Returns the columns of every line `apply` prints: its hosts' and its resources'.
    fn columns(&self) -> Columns {
        let hosts = self.hosts();
        let resources: Vec<String> = self
            .resources
            .iter()
            .map(|entry| entry.resource.to_string())
            .collect();
        columns(
            hosts
                .iter()
                .map(|(host, ..)| host.as_str())
                .chain(resources.iter().map(String::as_str)),
        )
    }

    /// Returns the plan's first line: the cluster, its count of hosts, and what the plan is read
    /// against.
    fn header(&self) -> String {
        let against = match &self.against {
            Against::Nothing => format!(
                "against nothing: the log's host `{}` did not answer within {} s",
                self.log,
                log::ANSWER.as_secs()
            ),
            Against::Newest(None) => String::from("against no declaration: the log holds none"),
            Against::Newest(Some(newest)) => format!(
                "against declaration {} of {:.0}",
                newest.offset, newest.time
            ),
        };
        let hosts = self.hosts().len();
        format!("cluster `{}`, {hosts} hosts, {against}", self.cluster)
    }

    /// Returns how many of the resources at the providers change, are unchanged and are
    /// unmanaged; `None` when the plan holds none.
    fn count(&self) -> Option<String> {
        let resources = &self.resources;
        if resources.is_empty() {
            return None;
        }
        let count = |change: provision::Change| {
            resources
                .iter()
                .filter(|entry| entry.change == change)
                .count()
        };
        let unchanged = count(provision::Change::Unchanged);
        let unmanaged = count(provision::Change::Unmanaged);
        Some(format!(
            "{} resources at the providers: {} change, {unchanged} unchanged, {unmanaged} \
             unmanaged",
            resources.len(),
            resources.len() - unchanged - unmanaged
        ))
    }
}

impl Display for Plan {
    /// Writes each host's line and each resource's that changes, one per line, in columns.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let columns = self.columns();
        for (host, change, system) in self.hosts() {
            writeln!(formatter, "{}", line(&columns, &host, change, system))?;
        }
        for entry in self
            .resources
            .iter()
            .filter(|entry| entry.change != provision::Change::Unchanged)
        {
            let subject = entry.resource.to_string();
            let line = line(&columns, &subject, entry.word(), entry.detail());
            writeln!(formatter, "{line}")?;
        }
        Ok(())
    }
}

/// What `apply` acts through once its plan is answered: the cluster and its log, the
/// composition, the root seed, the closures held in memory, this Mac with its system's
/// derivation, the log's folds when the log answered the plan, and the provider accounts.
struct Context<'a> {
    cluster: &'a Cluster,
    composition: &'a build::Cluster<'a>,
    root: &'a Seed<Root>,
    store: Store,
    held: Vec<TempTag>,
    mac: Option<(Mac<'a>, Derivation<System>)>,
    log: Log,
    folded: Option<Folded>,
    accounts: Accounts,
}

impl<'a> Context<'a> {
    /// Evaluates every host of `cluster` through `composition` and adds its closure to a store in
    /// memory, finds this Mac and its guests whose disk is absent, folds the log, and reads each
    /// provider account under `root` against what the cluster owns, with each host `replace`
    /// names replaced; returns the plan decided and what acting on it takes. A log that does not
    /// answer leaves the providers unplanned.
    ///
    /// # Errors
    ///
    /// A host failing to evaluate or its closure failing to add, the log refusing the fold of
    /// skipped declarations, and the provider plan refusing.
    async fn new(
        cluster: &'a Cluster,
        composition: &'a build::Cluster<'a>,
        root: &'a Seed<Root>,
        replace: &BTreeSet<Name>,
        daemon: &mut Daemon,
    ) -> Result<(Plan, Context<'a>)> {
        let declaration = &cluster.declaration;
        let store = Store::memory(cluster.endpoint());
        let mut builds = BTreeMap::new();
        let mut held = Vec::new();
        let ids = declaration.topology().hosts();
        for (host, &id) in ids {
            let evaluating = || format!("evaluating host `{host}`");
            let declared = declaration.host(host)?;
            let derivation = composition
                .system(declared)
                .await
                .with_context(evaluating)?;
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
                let derivation = mac.system(composition).await?;
                Some((mac, derivation))
            }
            None => None,
        };
        if mac.is_none() && cfg!(target_os = "macos") {
            eprintln!(
                "this Mac is no darwin host of the cluster by its host name; `belmont build \
                 <host>` makes it one"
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
        let providers = declaration.providers();
        #[expect(clippy::disallowed_methods, reason = "apply reads the accounts")]
        let accounts = declaration.accounts(root);
        let resources = match &folded {
            Some((.., provisions)) => {
                let provisions = provisions.borrow().clone();
                resources(&accounts, providers, &provisions, replace).await?
            }
            None => {
                if !providers.is_empty() {
                    eprintln!(
                        "the providers are not planned: the plan reads what the cluster owns \
                         from the log's host `{log_host}`; the next `belmont apply` plans them"
                    );
                }
                for (provider, account, why) in accounts.unopened() {
                    eprintln!("{provider}/{account}: {why}");
                }
                Vec::new()
            }
        };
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
            resources,
        };
        let context = Context {
            cluster,
            composition,
            root,
            store,
            held,
            mac,
            log,
            folded,
            accounts,
        };
        Ok((plan, context))
    }
}

impl Answers {
    /// Makes the plan's changes as its answers agree to them, through `context`: switches this
    /// Mac and brings up the guests it creates, reads the log again when the plan could not,
    /// builds each image a provider change creates an instance from, and appends the
    /// `Declaration`; then waits until an object host holds its closures, makes the provider
    /// changes, follows the cluster, and returns the run's exit code.
    ///
    /// # Errors
    ///
    /// Any step before the append, with nothing appended; the append refused; and, with the
    /// declaration standing, no object host taking the closures and the provider pass failing.
    async fn publish(self, context: Context<'_>, daemon: &mut Daemon) -> Result<ExitCode> {
        let (plan, answered) = self.into_parts();
        let columns = plan.columns();
        let log_host = format!("the log's host `{}`", plan.log);
        let Context {
            cluster,
            composition,
            root,
            store,
            held,
            mac,
            log,
            folded,
            accounts,
        } = context;
        let Plan {
            record,
            against,
            guests,
            resources,
            ..
        } = plan;
        let newest = against.newest();
        let plan = record.plan(newest.map(|newest| &newest.payload));
        let ((declarations, statuses, provisions), images, object_hosts) = async {
            if let Some((mac, derivation)) = &mac {
                let host = mac.host();
                match mac.switch(derivation, daemon).await {
                    Ok(system) => {
                        println!("{}", line(&columns, host.name(), Progress::Running, system));
                    }
                    Err(error) => {
                        let failure = Progress::Failed(Failure::Switch(format!("{error:#}")));
                        let system = System::from(derivation);
                        println!("{}", line(&columns, host.name(), failure, system));
                        return Err(error);
                    }
                }
                let guests = guests
                    .iter()
                    .map(|guest| cluster.declaration.host(guest))
                    .collect::<Result<Vec<_>, _>>()?;
                bootstrap::guests(cluster, composition, root, host, &guests, daemon).await?;
            }
            let folded = match folded {
                Some(folded) => folded,
                None => {
                    let folded = fold(&log).await.context(log_host.clone())?;
                    warn_skipped(&log, &log_host).await?;
                    folded
                }
            };
            let images = images(&resources, composition, root, daemon).await?;
            let object_hosts = reachable(cluster).await?;
            Ok::<_, anyhow::Error>((folded, images, object_hosts))
        }
        .await
        .context("nothing was appended")?;

        let mut failed = false;
        let hosts = cluster.declaration.topology().hosts();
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
        let belmont = protocol::version();
        if !statuses
            .borrow()
            .run_at_least(hosts.values().copied(), &belmont)
        {
            if record.encode_previous() != record.encode() {
                eprintln!(
                    "a host has yet to report belmont {belmont}; the declaration is appended at \
                     the version the belmont before reads"
                );
            }
            writer = writer.previous();
        }
        let appended = writer.append(&record).await.map_err(|error| match error {
            log::Error::Conflict { found, .. } => anyhow!(
                "the log holds declaration {found}, appended since this plan read {}; run \
                 `belmont apply` again to plan against it",
                planned.map_or_else(|| String::from("none"), |offset| offset.to_string())
            )
            .context("nothing was appended"),
            error @ log::Error::TimedOut { .. } => anyhow::Error::from(error).context(format!(
                "{log_host}: the log may hold the declaration; `belmont read declaration` shows it"
            )),
            error => anyhow::Error::from(error).context("nothing was appended"),
        })?;
        eprintln!("appended declaration {appended}");

        let object_host = hold(&store, &object_hosts, &closures)
            .await
            .with_context(|| format!("declaration {appended} stands"))?;
        eprintln!(
            "object host `{object_host}` holds the {} derivation closures",
            closures.len()
        );

        for note in accounts.sweep().await {
            eprintln!("{note}");
        }
        let providers = cluster.declaration.providers();
        let mut writer = log
            .writer::<Provision>()
            .after(provisions.borrow().newest());
        let append = async |provision: &Provision| {
            writer
                .append(provision)
                .await
                .map_err(|error| provision::Error::Append(format!("{log_host}: {error}")))
        };
        let report = |event: Event| match event {
            Event::Line(resource, word, detail) => {
                println!("{}", line(&columns, &resource.to_string(), word, detail));
            }
            Event::Note(note) => eprintln!("{note}"),
        };
        let pass = accounts.pass(&resources, answered, &images.1, append, report);
        let passed = tokio::select! {
            passed = pass => passed.with_context(|| format!("declaration {appended} stands"))?,
            interrupted = tokio::signal::ctrl_c() => {
                interrupted.context("listening for an interrupt")?;
                for note in accounts.sweep().await {
                    eprintln!("{note}");
                }
                let (staging, _) = images;
                if let Err(error) = staging.close() {
                    eprintln!("left: the stamped images' directory: {error}; delete it by hand");
                }
                eprintln!(
                    "interrupted during the provider changes; declaration {appended} stands, the \
                     staging this run made is deleted, and the next `belmont apply` plans what \
                     is left"
                );
                return Ok(ExitCode::from(INTERRUPTED));
            }
        };
        let (staging, _) = images;
        let mut left = passed.left.clone();
        if let Err(error) = staging.close() {
            left.push(format!("the stamped images' directory: {error}"));
        }
        if let Some(stopped) = &passed.stopped {
            eprintln!("{stopped}");
        }
        let unmade: BTreeSet<&Name> = resources
            .iter()
            .filter_map(Entry::image)
            .filter(|host| !passed.created.contains(*host))
            .collect();
        let waiting: Vec<_> = waiting
            .into_iter()
            .filter(|(host, ..)| !unmade.contains(host))
            .collect();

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
        failed |= outcome == Some(Outcome::Failed) || passed.stopped.is_some() || !left.is_empty();
        for host in passed.created.iter().chain(&passed.restarted) {
            if answers(cluster, hosts[host]).await {
                let detail = String::from("its new machine answers");
                println!("{}", line(&columns, host, Progress::Running, detail));
            } else {
                failed = true;
                let output = accounts
                    .serial_output(providers, host, SERIAL_LINES)
                    .await
                    .unwrap_or_else(|error| {
                        format!("its serial output could not be read: {error}")
                    });
                println!(
                    "{}",
                    line(
                        &columns,
                        host,
                        Progress::Failed(Failure::Switch(format!(
                            "its new machine did not answer within {} s",
                            QUIET.as_secs()
                        ))),
                        output
                    )
                );
            }
        }
        for left in &left {
            eprintln!("left: {left}; delete it by hand");
        }
        Ok(match outcome {
            None => ExitCode::from(INTERRUPTED),
            Some(_) if failed => ExitCode::FAILURE,
            Some(_) => ExitCode::SUCCESS,
        })
    }
}

/// Returns whether the host `id` answers on exec's protocol within [`QUIET`], tried every
/// [`log::ANSWER`]: after its instance was created, replaced or restarted, only its new machine can.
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

/// How many of an instance's last serial lines `apply` prints when its host never appeared.
const SERIAL_LINES: usize = 40;

/// Reads each account `accounts` opens, and returns the plan of `providers` against what
/// `provisions` owns, with each host `replace` names replaced.
async fn resources(
    accounts: &Accounts,
    providers: &provision::Declaration,
    provisions: &Provisions,
    replace: &BTreeSet<Name>,
) -> Result<Vec<Entry>> {
    let held = accounts.read(provisions).await;
    let declared = providers.declared(provisions, &held, replace)?;
    Ok(provision::plan(&declared, provisions, &held))
}

/// Builds the image of each host whose instance `plan` creates, stamped with its credential,
/// as [`crate::build::image`] writes it, in a new temporary directory, and returns the directory
/// with each image's path by host.
async fn images(
    plan: &[Entry],
    composition: &build::Cluster<'_>,
    root: &Seed<Root>,
    daemon: &mut Daemon,
) -> Result<(tempfile::TempDir, BTreeMap<Name, PathBuf>)> {
    let staging = tempfile::tempdir()?;
    let mut images = BTreeMap::new();
    for host in plan.iter().filter_map(Entry::image) {
        eprintln!("building host `{host}`'s image");
        let path = staging.path().join(format!("{host}.raw"));
        crate::build::image(composition, root, host, daemon, path.clone()).await?;
        images.insert(host.clone(), path);
    }
    Ok((staging, images))
}

/// Returns the columns of the lines `apply` prints on standard output, a subject, a word and a
/// detail: the subject's as wide as the longest of `subjects`, hosts and resources, the word's
/// as wide as [`WORD`].
fn columns<'a>(subjects: impl Iterator<Item = &'a str>) -> Columns {
    Columns::fit(subjects.map(|subject| [subject, WORD]))
}

/// The longest word of a line.
const WORD: &str = "unchanged";

/// Returns the line of `subject`, a host or a resource, of `word` and `detail` in `columns`.
fn line(
    columns: &Columns,
    subject: &(impl AsRef<str> + ?Sized),
    word: impl Display,
    detail: impl Display,
) -> String {
    columns.line([subject.as_ref(), &word.to_string(), &detail.to_string()])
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
                    _ => system.to_string(),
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
        let mut stdout = io::stdout().lock();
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
                let mut stdout = io::stdout().lock();
                for (host, detail) in report.pending() {
                    writeln!(stdout, "{}", line(columns, &host, Progress::Pending, detail))?;
                }
                eprintln!(
                    "nothing heard for {} s; the cluster keeps converging to declaration {}, \
                     and `belmont` shows each host",
                    QUIET.as_secs(),
                    report.declaration
                );
                return Ok(Some(Outcome::Converging));
            }
            interrupted = &mut interrupt => {
                interrupted.context("listening for an interrupt")?;
                eprintln!(
                    "interrupted; the cluster keeps converging to declaration {}, and `belmont` \
                     shows each host",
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
    use std::path::Path;
    use std::process::Stdio;

    use nix::StorePath;
    use protocol::Status;
    use tokio::process::Command;

    use super::*;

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

        /// Runs `nix-store` on this store with `arguments`, and returns the store paths it prints.
        async fn query(&self, arguments: &[&str]) -> BTreeSet<StorePath> {
            #[expect(
                clippy::disallowed_methods,
                reason = "the test prepares its fixture with nix's own tools"
            )]
            let mut query = Command::new("nix-store");
            query.arg("--store").arg(&self.root).args(arguments);
            lines(&mut query).await
        }
    }

    /// Runs `command` and returns the store paths it prints, one per line.
    async fn lines(command: &mut Command) -> BTreeSet<StorePath> {
        let output = command
            .stderr(Stdio::inherit())
            .output()
            .await
            .expect("runs");
        assert!(output.status.success(), "{command:?}: {}", output.status);
        String::from_utf8(output.stdout)
            .expect("utf-8")
            .lines()
            .map(|line| line.parse().expect("a store path"))
            .collect()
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
            #[expect(
                clippy::disallowed_methods,
                reason = "the test prepares its fixture with nix's own tools"
            )]
            let mut command = Command::new("nix-instantiate");
            command
                .arg("--store")
                .arg(&evaluated.root)
                .args(["--expr", SYSTEMS, "--attr", attribute]);
            command
        };
        let drv_path = lines(&mut instantiate("x86_64"))
            .await
            .pop_first()
            .expect("a .drv");
        let other = lines(&mut instantiate("aarch64"))
            .await
            .pop_first()
            .expect("a .drv");
        let out_path = evaluated
            .query(&["--query", "--outputs", &drv_path.to_string()])
            .await
            .pop_first()
            .expect("an output");
        let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await
            .expect("an endpoint");
        let store = Store::memory(&endpoint);
        let (build, _tag) = add(
            &store,
            nix::test_utils::derivation(drv_path.clone(), out_path),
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
        let requisites = evaluated
            .query(&["--query", "--requisites", &drv_path.to_string()])
            .await;
        #[expect(
            clippy::disallowed_methods,
            reason = "the test lists a store's paths with nix's own tools"
        )]
        let held = lines(
            Command::new("nix")
                .args(["--extra-experimental-features", "nix-command"])
                .args(["path-info", "--all", "--store"])
                .arg(&installed.root),
        )
        .await;
        assert_eq!(held, requisites);
        let foreign = evaluated
            .query(&["--query", "--requisites", &other.to_string()])
            .await;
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
            resources: Vec::new(),
        }
    }

    /// Returns `plan` as `apply` prints it: its header, its lines, and its count of resources.
    fn printed(plan: &Plan) -> (String, Vec<String>, Option<String>) {
        let lines = plan.to_string().lines().map(str::to_owned).collect();
        (plan.header(), lines, plan.count())
    }

    // Against a recorded declaration of `a`, `b` and `old`, a declaration that keeps `a`, changes
    // `b`, adds `client` and drops `old` plans one line of each word, in the order of the hosts'
    // names, each naming the system; against no declaration every host is new.
    #[test]
    fn plan_is_one_line_per_host_against_the_logs_declaration() {
        let newest = record(9, PROCESS, declaration(&[("a", 1), ("b", 1), ("old", 1)]));
        let time = format!("{:.0}", newest.time);
        let declared = [("a", 1), ("b", 2), ("client", 1)];
        let against = Against::Newest(Some(newest));
        assert_eq!(
            printed(&plan(&declared, against)),
            (
                format!("cluster `dev`, 4 hosts, against declaration 9 of {time}"),
                vec![
                    format!("a       unchanged  {}", system("a", 1)),
                    format!("b       changes    {}", system("b", 2)),
                    format!("client  new        {}", system("client", 1)),
                    format!("old     removed    {}", system("old", 1)),
                ],
                None,
            )
        );
        assert_eq!(
            printed(&plan(&declared[..1], Against::Newest(None))),
            (
                String::from("cluster `dev`, 1 hosts, against no declaration: the log holds none"),
                vec![format!("a  new        {}", system("a", 1))],
                None,
            )
        );
    }

    // A first run on a Mac whose host name names no host: the log, in a guest yet to exist, does
    // not answer, so the plan is against nothing; the guest `a` is one this Mac creates; the Mac's
    // line is new; and the plan asks whether the Mac is host `laptop`.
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
            (
                String::from(
                    "cluster `dev`, 2 hosts, against nothing: the log's host `a` did not answer \
                     within 30 s"
                ),
                vec![
                    format!(
                        "a       new        {} (a guest this Mac creates)",
                        system("a", 1)
                    ),
                    format!("laptop  new        {}", system("laptop", 1)),
                ],
                None,
            )
        );
        assert_eq!(first.confirms(), Some(("studio.local", &laptop)));
    }

    // A Mac its host name names is never asked; its line reads against the system it runs.
    #[test]
    fn named_mac_is_not_asked() {
        let named = Plan {
            mac: Some((name("laptop"), Change::Unchanged, system("laptop", 1))),
            ..plan(&[("a", 1)], Against::Newest(None))
        };
        assert_eq!(
            printed(&named).1,
            [
                format!("a       new        {}", system("a", 1)),
                format!("laptop  unchanged  {}", system("laptop", 1)),
            ]
        );
        assert_eq!(named.confirms(), None);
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
                    .push(line(&self.columns, &host, progress, detail));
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
                format!("a  built      {}", system("a", 2)),
                format!("a  running    {}", system("a", 2)),
                String::from(
                    "b  failed     build: error: builder failed\n              exit code 1"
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
        let indent = " ".repeat(14);
        let lines: String = (5..=29)
            .map(|index| format!("\n{indent}line {index}"))
            .collect();
        assert_eq!(
            recorded.printed,
            [format!("b  failed     build: error: builder failed{lines}")]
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
                format!("a  running    {}", system("a", 2)),
                format!("b  built      {}", system("b", 2)),
                String::from("b  failed     switch: switch-to-configuration failed"),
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
                .map(|(host, detail)| line(&recorded.columns, host, Progress::Pending, detail))
                .collect::<Vec<_>>(),
            [format!(
                "b  pending    built; no switch to {} reported",
                system("b", 2)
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

    // A belmont built outside the flake has no locked reference for the cluster's flake: apply
    // refuses before anything is evaluated, and writes neither flake.nix nor cluster.lock.
    #[tokio::test]
    async fn a_belmont_without_a_locked_reference_refuses_and_writes_nothing() {
        let infra = tempfile::tempdir().expect("a directory");
        let dir = infra.path().join("clusters/dev");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/lock/tests/fixture");
        copy(&fixture, infra.path());
        let locked = fs_err::read_to_string(dir.join("cluster.lock")).expect("the fixture's lock");
        let seed = infra.path().join("seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&seed, hex).expect("the known-answer seed");
        let settings = Settings {
            infra: infra.path().to_owned(),
            seed: Some(seed),
            cluster: None,
        };
        let options = Options {
            dry_run: true,
            ..Options::default()
        };
        let refused = run(&settings, options)
            .await
            .expect_err("no locked reference");
        assert!(
            format!("{refused:#}").contains("no locked reference"),
            "{refused:#}"
        );
        assert!(!dir.join("flake.nix").exists());
        assert_eq!(
            fs_err::read_to_string(dir.join("cluster.lock")).expect("the lock"),
            locked
        );
    }
}
