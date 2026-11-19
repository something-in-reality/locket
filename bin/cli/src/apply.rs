//! `belmont apply [--update [<name>...]] [--dry-run]`: plan, publish, and report each build and
//! switch.
//!
//! It opens the declaration, resolving what `cluster.lock` lacks and the pins `--update` names,
//! with belmont's own pin always this belmont's; evaluates every host's system to its derivation
//! and adds the derivation's closure to a store in memory; and prints the plan, one line per host
//! against the newest `Declaration` the log holds. Then it serves those closures, appends a
//! `Declaration` conditional on the one the plan read, waits until an object host holds every
//! closure the record names, and follows the `deploy`, `status` and `diagnostic` topics, printing
//! each change of a host's [`Progress`] until every host it waits for runs its system or has
//! failed, or until nothing has been heard for [`QUIET`]. A failed build's line holds the last
//! lines its builder forwarded before the build's `Deploy`. It waits for each host the plan names
//! changed or new, and each unchanged host that runs another system than its own as the plan is
//! read; a diagnostic from one of them or from its builder is heard.
//!
//! A darwin host is evaluated with the rest and is part of nothing `apply` publishes or waits
//! for: `belmont build` builds its system, and nix-darwin activates it. The log holds nothing of
//! it, so the plan holds its line only on the host itself, the machine that bears its name,
//! against the system that machine runs; on any other machine standard error names it.
//!
//! Standard output holds one line per host and event, `<host> <word> <detail>` in columns, so a
//! program reads it with `awk`; standard error holds what the run does between them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display};
use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::future::{join_all, select_ok, try_join_all};
use identity::{EndpointId, Format as _, Host, Id, Name, Root, Seed};
use iroh::protocol::Router;
use iroh_blobs::api::TempTag;
use lock::PinName;
use log::{Offset, Record};
use nix::{Daemon, Derivation, StorePath, System};
use object::Store;
use protocol::{
    Build, Closure, Declaration, Declarations, Deploy, Deploys, Diagnostic, Failure, Progress,
    Statuses,
};
use provision::{Accounts, Answers, Entry, Event, Provision, Provisions, Removal, Settle};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use crate::build::secrets_left_out;
use crate::cluster::{Cluster, answer, warn_skipped};
use crate::columns::Columns;
use crate::settings::Settings;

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

/// The link to the system a machine runs, which NixOS's and nix-darwin's activation both write.
const CURRENT_SYSTEM: &str = "/run/current-system";

/// The exit code of an `apply` an interrupt ended: 128 and `SIGINT`.
const INTERRUPTED: u8 = 130;

/// What `apply` is told beside the declaration: the pins it resolves again, whether it stops at
/// the plan, whether a removal deletes without a terminal to ask at, and the hosts whose instance
/// it replaces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) update: BTreeSet<PinName>,
    pub(crate) dry_run: bool,
    pub(crate) delete: bool,
    pub(crate) replace: BTreeSet<Name>,
}

/// Applies the declaration `settings` names: plans, and unless `options` names a dry run,
/// publishes, makes the provider changes, and reports.
pub(crate) async fn run(settings: &Settings, options: Options) -> Result<ExitCode> {
    let Options {
        mut update,
        dry_run,
        delete,
        replace,
    } = options;
    let root = settings.root()?;
    update.insert(PinName::Belmont);
    let declaration = settings.declaration(&root, &update).await?;
    let name = declaration.name().clone();
    let mut daemon = Daemon::connect()
        .await
        .context("connecting to the local nix daemon")?;
    let cluster = Cluster::new(declaration, &root).await?;
    cluster
        .close_after(async {
    let declaration = &cluster.declaration;
    let composition = build::Cluster::new(&mut daemon, declaration)
        .await
        .context("adding the infra directory to the nix store")?;
    let store = Store::memory(cluster.endpoint());
    let mut builds = BTreeMap::new();
    let mut held = Vec::new();
    for host in declaration.hosts() {
        let evaluating = || format!("evaluating host `{}`; nothing was appended", host.name());
        let derivation = composition.system(host).await.with_context(evaluating)?;
        let builder = declaration.builder(host).map(lock::Host::id);
        let (build, tag) = add(&store, derivation, builder, &mut daemon)
            .await
            .with_context(evaluating)?;
        builds.insert(host.id(), build);
        held.push(tag);
    }
    let record = Declaration::new(declaration.topology().clone(), builds)?;
    let uname = rustix::system::uname();
    let nodename = uname.nodename().to_string_lossy();
    let running = fs_err::read_link(CURRENT_SYSTEM).ok();
    let (mut darwin, mut elsewhere) = (Vec::new(), Vec::new());
    for host in declaration.darwin_hosts() {
        let name = host.name();
        let derivation = composition
            .darwin_system(host)
            .await
            .with_context(|| format!("evaluating host `{name}`; nothing was appended"))?;
        let system = derivation.out_path().clone();
        match darwin_change(name, &nodename, running.as_deref(), &system) {
            Some(change) => darwin.push((name.clone(), change, system)),
            None => elsewhere.push(name.clone()),
        }
    }

    let (log, log_host) = cluster.log();
    let log_host = format!("the log's host `{log_host}`");
    let declarations = log.fold(Declaration::newest);
    let statuses = log.fold(Statuses::insert);
    let provisions = log.fold(Provisions::insert);
    let folded =
        async { Ok::<_, log::Error>((declarations.await?, statuses.await?, provisions.await?)) };
    let declarations = answer(&log_host, folded)
        .await
        .and_then(|folded| folded.map_err(anyhow::Error::from));
    let newest = match &declarations {
        Ok((declarations, ..)) => declarations.borrow().clone(),
        Err(_) => None,
    };
    if declarations.is_ok() {
        warn_skipped(&log, &log_host).await?;
    }
    let providers = declaration.providers();
    #[expect(clippy::disallowed_methods, reason = "apply reads the accounts")]
    let accounts = providers.open(&root);
    let resources = match &declarations {
        Ok((.., provisions)) => {
            let provisions = provisions.borrow().clone();
            resources(&accounts, providers, &provisions, &replace).await?
        }
        Err(_) => Vec::new(),
    };
    let plan = plan(&record, newest.as_ref().map(|newest| &newest.payload));
    let mut planned: Vec<(&Name, Change, String)> = plan
        .iter()
        .map(|(host, _, change, system)| (host, *change, system.to_string()))
        .collect();
    planned.extend(
        darwin
            .iter()
            .map(|(host, change, system)| (host, *change, system.to_string())),
    );
    planned.sort_by_key(|(host, ..)| *host);
    let subjects: Vec<String> = resources
        .iter()
        .map(|entry| entry.resource.to_string())
        .collect();
    let columns = columns(
        planned
            .iter()
            .map(|(host, ..)| host.as_str())
            .chain(subjects.iter().map(String::as_str)),
    );
    let against = match (&declarations, &newest) {
        (Err(_), _) => format!(
            "against nothing: {log_host} did not answer within {} s",
            log::ANSWER.as_secs()
        ),
        (Ok(_), None) => String::from("against no declaration: the log holds none"),
        (Ok(_), Some(newest)) => format!(
            "against declaration {} of {:.0}",
            newest.offset, newest.time
        ),
    };
    eprintln!("cluster `{name}`, {} hosts, {against}", planned.len());
    for host in &elsewhere {
        eprintln!(
            "`{host}` is a darwin host, outside the plan on this machine: build it with \
             `belmont build {host}` on `{host}`"
        );
    }
    for host in declaration.darwin_hosts() {
        if let Some(left_out) = secrets_left_out(host.name(), host.secrets().len()) {
            eprintln!("{left_out}");
        }
    }
    let mut stdout = io::stdout().lock();
    for (host, change, system) in &planned {
        writeln!(stdout, "{}", line(&columns, host, change, system))?;
    }
    for entry in resources
        .iter()
        .filter(|entry| entry.change != provision::Change::Unchanged)
    {
        let subject = entry.resource.to_string();
        writeln!(
            stdout,
            "{}",
            line(&columns, &subject, entry.word(), entry.detail())
        )?;
    }
    drop(stdout);
    if !resources.is_empty() {
        let unchanged = resources
            .iter()
            .filter(|entry| entry.change == provision::Change::Unchanged)
            .count();
        eprintln!(
            "{} resources at the providers: {} change, {unchanged} unchanged",
            resources.len(),
            resources.len() - unchanged
        );
    }
    if dry_run {
        eprintln!("dry run: nothing appended");
        return Ok(ExitCode::SUCCESS);
    }
    let (declarations, statuses, provisions) = declarations.context("nothing was appended")?;
    if let Some(entry) = resources
        .iter()
        .find(|entry| matches!(entry.change, provision::Change::Conflict(_)))
    {
        bail!(
            "{} conflicts: {}; nothing was appended",
            entry.resource,
            entry.detail()
        );
    }
    let removal = removal(&resources, delete)?;
    let settle = settle(&resources)?;
    let images = images(&resources, &cluster, &composition, &root, &mut daemon).await?;
    let hosts = declaration.topology().hosts();
    let waiting: Vec<_> = plan
        .iter()
        .filter(|(_, id, change, system)| match change {
            Change::Removed => false,
            Change::Unchanged => statuses
                .borrow()
                .running(*id)
                .is_none_or(|status| status.payload.system != *system),
            Change::Changes | Change::New => true,
        })
        .map(|(host, id, _, system)| (host.clone(), *id, system.clone()))
        .collect();

    let authors: BTreeSet<EndpointId> = waiting
        .iter()
        .flat_map(|(_, id, _)| std::iter::once(*id).chain(record.builder(*id)))
        .map(EndpointId::from)
        .collect();

    let router = Router::builder(cluster.endpoint().clone())
        .accept(object::ALPN, store.clone())
        .spawn();
    let object_hosts = reachable(&cluster).await.context("nothing was appended")?;
    let builds = record.builds().values();
    let closures: BTreeSet<Closure> = builds.map(|build| build.closure).collect();
    let planned = newest.as_ref().map(|newest| newest.offset);
    let mut writer = log.writer().after(planned);
    let belmont = protocol::version();
    if !statuses
        .borrow()
        .run_at_least(hosts.values().copied(), &belmont)
    {
        if record.encode_previous() != record.encode() {
            eprintln!(
                "a host has yet to report belmont {belmont}; the declaration is appended at the \
                 version the belmont before reads"
            );
        }
        writer = writer.previous();
    }
    let appended =
        answer(&log_host, writer.append(&record))
            .await?
            .map_err(|error| match error {
                log::Error::Conflict { found, .. } => anyhow!(
                    "the log holds declaration {found}, appended since this plan read {}; nothing \
                 was appended; run `belmont apply` again to plan against it",
                    planned.map_or_else(|| String::from("none"), |offset| offset.to_string())
                ),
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
    let mut writer = log
        .writer::<Provision>()
        .after(provisions.borrow().newest());
    let append = async |provision: &Provision| {
        tokio::time::timeout(log::ANSWER, writer.append(provision))
            .await
            .map_err(|_| {
                provision::Error::Append(format!(
                    "{log_host} did not answer within {} s",
                    log::ANSWER.as_secs()
                ))
            })?
            .map_err(|error| provision::Error::Append(error.to_string()))
    };
    let report = |event: Event| match event {
        Event::Line(resource, word, detail) => {
            println!("{}", line(&columns, &resource.to_string(), word, detail));
        }
        Event::Note(note) => eprintln!("{note}"),
    };
    let pass = accounts.pass(
        providers,
        &resources,
        Answers { removal, settle },
        &images.1,
        append,
        report,
    );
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
                 staging this run made is deleted, and the next `belmont apply` plans what is \
                 left"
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

    let deploys = answer(&log_host, log.fold(Deploys::insert)).await??;
    let insert = move |diagnostics: &mut Diagnostics, record: Record<Diagnostic>| {
        if authors.contains(&record.author) {
            diagnostics.entry(record.author).or_default().push(record);
        }
    };
    let diagnostics = answer(&log_host, log.after(appended).fold(insert)).await??;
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
    let mut failed = outcome == Outcome::Failed || passed.stopped.is_some() || !left.is_empty();
    for host in passed.created.iter().chain(&passed.restarted) {
        if answers(&cluster, hosts[host]).await {
            let detail = String::from("its new machine answers");
            println!("{}", line(&columns, host, Progress::Running, detail));
        } else {
            failed = true;
            let output = accounts
                .serial_output(providers, host, SERIAL_LINES)
                .await
                .unwrap_or_else(|error| format!("its serial output could not be read: {error}"));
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
        Outcome::Interrupted => outcome.into(),
        _ if failed => ExitCode::FAILURE,
        _ => outcome.into(),
    })
        })
        .await
}

/// Returns whether the host `id` answers on exec's protocol within [`QUIET`], tried every
/// [`log::ANSWER`]: after its instance was created, replaced or restarted, only its new machine can.
async fn answers(cluster: &Cluster, id: Id<Host>) -> bool {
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

/// Reads each account `accounts` opens, and returns the plan of
/// `providers` against what `provisions` owns, with each host `replace` names replaced. Reads
/// nothing when the declaration holds no account and the cluster owns nothing.
async fn resources(
    accounts: &Accounts,
    providers: &provision::Declaration,
    provisions: &Provisions,
    replace: &BTreeSet<Name>,
) -> Result<Vec<Entry>> {
    if providers.is_empty() && provisions.iter().next().is_none() {
        return Ok(Vec::new());
    }
    let held = accounts.read().await;
    let declared = providers.declared(provisions, &held, replace)?;
    Ok(provision::plan(&declared, provisions, &held))
}

/// Returns whether `standard input` is a terminal to ask at.
fn terminal() -> bool {
    io::stdin().is_terminal()
}

/// Asks `question` on standard error and returns the answer's first character, lower case.
fn ask(question: &str) -> Result<char> {
    eprint!("{question} ");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer
        .trim()
        .chars()
        .next()
        .unwrap_or('n')
        .to_ascii_lowercase())
}

/// Returns the answer to the removal question of `plan`: asked at a terminal, `--delete`
/// without one. A plan without removals deletes nothing.
fn removal(plan: &[Entry], delete: bool) -> Result<Removal> {
    let count = plan.iter().filter(|entry| entry.is_removal()).count();
    if count == 0 {
        return Ok(Removal::Delete);
    }
    if !terminal() {
        return match delete {
            true => Ok(Removal::Delete),
            false => bail!(
                "the plan removes {count} resources and standard input is no terminal; nothing was \
                 appended; pass --delete"
            ),
        };
    }
    match ask(&format!(
        "delete {count} resources, or orphan them? [d/o/N]"
    ))? {
        'd' => Ok(Removal::Delete),
        'o' => Ok(Removal::Orphan),
        _ => bail!("nothing was appended"),
    }
}

/// Returns the answer to the question of `plan`'s pending creates, asked at a terminal.
fn settle(plan: &[Entry]) -> Result<Settle> {
    let count = plan
        .iter()
        .filter(|entry| matches!(entry.change, provision::Change::Pending { .. }))
        .count();
    if count == 0 {
        return Ok(Settle::Create);
    }
    if !terminal() {
        bail!(
            "{count} creates have no outcome and standard input is no terminal; nothing was \
             appended; run `belmont apply` at a terminal to settle them"
        );
    }
    match ask(&format!(
        "{count} creates have no outcome; [c]reate them again, [f]orget them, or [N]"
    ))? {
        'c' => Ok(Settle::Create),
        'f' => Ok(Settle::Forget),
        _ => bail!("nothing was appended"),
    }
}

/// Builds the image of each host whose instance `plan` creates, stamped with its credential,
/// in a new temporary directory, and returns the directory with each image's path by host.
async fn images(
    plan: &[Entry],
    cluster: &Cluster,
    composition: &build::Cluster<'_>,
    root: &Seed<Root>,
    daemon: &mut Daemon,
) -> Result<(tempfile::TempDir, BTreeMap<Name, PathBuf>)> {
    let staging = tempfile::tempdir()?;
    let mut images = BTreeMap::new();
    for host in plan.iter().filter_map(Entry::image) {
        let declared = cluster.declaration.host(host)?;
        let credential = cluster.declaration.credential(root, declared)?;
        eprintln!("building host `{host}`'s image");
        let image = composition
            .boot_image(declared)
            .await
            .with_context(|| {
                format!("evaluating the image of host `{host}`; nothing was appended")
            })?
            .build(daemon, &staging.path().join(format!("{host}-image")))
            .await
            .with_context(|| {
                format!("building the image of host `{host}`; nothing was appended")
            })?;
        let path = staging.path().join(format!("{host}.raw"));
        let stamped = path.clone();
        tokio::task::spawn_blocking(move || image.stamp(&credential, stamped))
            .await?
            .with_context(|| format!("stamping the image of host `{host}`"))?;
        images.insert(host.clone(), path);
    }
    Ok((staging, images))
}

/// How a host's system changes between the newest `Declaration` the log holds and the one
/// `apply` appends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// The host's system is the one the log's declaration names.
    Unchanged,
    /// The host's system is another than the one the log's declaration names.
    Changes,
    /// The log's declaration names no system for the host.
    New,
    /// The log's declaration names a system for a host the declaration no longer names.
    Removed,
}

impl Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Change::Unchanged => "unchanged",
            Change::Changes => "changes",
            Change::New => "new",
            Change::Removed => "removed",
        })
    }
}

/// Returns the plan: each host `declared` builds a system for, with its name, its system and how
/// it changes against `newest`, the log's newest declaration, and each host `newest` builds for
/// that `declared` lacks, as removed with the system `newest` names; in the order of the hosts'
/// names.
fn plan(
    declared: &Declaration,
    newest: Option<&Declaration>,
) -> Vec<(Name, Id<Host>, Change, System)> {
    let held = |host| newest.and_then(|newest| newest.build(host));
    let mut plan: Vec<_> = systems(declared)
        .map(|(name, host, system)| {
            let change = match held(host).map(Build::system) {
                None => Change::New,
                Some(held) if held == system => Change::Unchanged,
                Some(_) => Change::Changes,
            };
            (name.clone(), host, change, system)
        })
        .collect();
    let removed = newest
        .into_iter()
        .flat_map(systems)
        .filter(|(_, host, _)| declared.build(*host).is_none())
        .map(|(name, host, system)| (name.clone(), host, Change::Removed, system));
    plan.extend(removed);
    plan.sort_by(|one, two| one.0.cmp(&two.0));
    plan
}

/// Returns each host `declaration` builds a system for, by the name its topology gives it, with
/// its id and the system.
fn systems(declaration: &Declaration) -> impl Iterator<Item = (&Name, Id<Host>, System)> {
    let hosts = declaration.topology().hosts().iter();
    hosts.filter_map(|(name, &host)| Some((name, host, declaration.build(host)?.system())))
}

/// Returns how the darwin host `host`'s `system` changes on the machine whose host name is
/// `nodename`, which runs the system `running`. The machine is the host when the first label of
/// its host name is the host's name, and its line is new when it runs no system; on any other
/// machine the host has no line, since nothing there holds what it runs.
fn darwin_change(
    host: &Name,
    nodename: &str,
    running: Option<&Path>,
    system: &StorePath,
) -> Option<Change> {
    let label = nodename.split('.').next().unwrap_or_default();
    label
        .eq_ignore_ascii_case(host.as_str())
        .then(|| match running {
            None => Change::New,
            Some(running) if running == PathBuf::from(system) => Change::Unchanged,
            Some(_) => Change::Changes,
        })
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

/// How an `apply` ended: every host it waited for runs its system, some are still on their way,
/// a build or a switch failed, or an interrupt came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Every host runs its system.
    Converged,
    /// Some host neither runs its system nor failed, and none failed.
    Converging,
    /// A build or a switch failed.
    Failed,
    /// An interrupt ended the report.
    Interrupted,
}

impl From<Outcome> for ExitCode {
    /// Returns success unless a build or a switch failed or an interrupt came.
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Converged | Outcome::Converging => ExitCode::SUCCESS,
            Outcome::Failed => ExitCode::FAILURE,
            Outcome::Interrupted => ExitCode::from(INTERRUPTED),
        }
    }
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
    /// and returns each host whose progress changed, with its line's detail. A host's `Deploy`
    /// counts once the declaration fold holds the report's declaration. A failed build's detail
    /// holds the build's log from `diagnostics`.
    fn update(
        &mut self,
        declaration: Option<&Record<Declaration>>,
        deploys: &Deploys,
        statuses: &Statuses,
        diagnostics: &Diagnostics,
    ) -> Vec<(Name, Progress, String)> {
        let declaration = declaration.filter(|newest| newest.offset == self.declaration);
        let mut changed = Vec::new();
        for (host, (id, system, printed)) in &mut self.hosts {
            if printed.is_final() {
                continue;
            }
            let deploy = declaration.and_then(|declaration| deploys.get(declaration, *id));
            let progress = statuses.progress(*id, system, self.declaration, deploy);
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

    /// Returns how the report stands: failed when a build or a switch failed, converged when
    /// every host runs its system, and pending otherwise.
    fn outcome(&self) -> Outcome {
        let progress = || self.hosts.values().map(|(.., progress)| progress);
        if progress().any(|progress| matches!(progress, Progress::Failed(_))) {
            Outcome::Failed
        } else if progress().all(|progress| *progress == Progress::Running) {
            Outcome::Converged
        } else {
            Outcome::Converging
        }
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
/// an interrupt comes. Returns how it ended.
async fn follow(report: &mut Report, columns: &Columns, folds: Folds) -> Result<Outcome> {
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
            return Ok(outcome);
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
            return Ok(outcome);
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
                return Ok(Outcome::Converging);
            }
            interrupted = &mut interrupt => {
                interrupted.context("listening for an interrupt")?;
                eprintln!(
                    "interrupted; the cluster keeps converging to declaration {}, and `belmont` \
                     shows each host",
                    report.declaration
                );
                return Ok(Outcome::Interrupted);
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

/// Returns each object host that answers on the object store's protocol within [`answer`]'s
/// bound, by name.
async fn reachable(cluster: &Cluster) -> Result<Vec<(Name, EndpointId)>> {
    let topology = cluster.declaration.topology();
    let attempts = topology.roles().object().iter().map(|name| async move {
        let id = topology.hosts()[name].into();
        let host = format!("object host `{name}`");
        let connected = answer(&host, cluster.endpoint().connect(id, object::ALPN))
            .await
            .and_then(|connected| connected.with_context(|| host.clone()));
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
    use std::process::Stdio;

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
            Derivation::new(drv_path.clone(), out_path),
            Some(endpoint.id().into()),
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
        System::from(path.parse::<StorePath>().expect("a store path"))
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
                    derivation: Derivation::new(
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

    /// Returns the plan of `declared` against `newest` as `apply` prints it.
    fn printed(declared: &[(&str, u8)], newest: Option<&Declaration>) -> Vec<String> {
        let plan = plan(&declaration(declared), newest);
        let columns = columns(plan.iter().map(|(host, ..)| host.as_str()));
        plan.iter()
            .map(|(host, _, change, system)| line(&columns, host, change, system))
            .collect()
    }

    // Against a recorded declaration of `a`, `b` and `old`, a declaration that keeps `a`, changes
    // `b`, adds `client` and drops `old` plans one line of each word, in the order of the hosts'
    // names, each naming the system; against no declaration every host is new.
    #[test]
    fn plan_is_one_line_per_host_against_the_logs_declaration() {
        let newest = declaration(&[("a", 1), ("b", 1), ("old", 1)]);
        let declared = [("a", 1), ("b", 2), ("client", 1)];
        assert_eq!(
            printed(&declared, Some(&newest)),
            [
                format!("a       unchanged  {}", system("a", 1)),
                format!("b       changes    {}", system("b", 2)),
                format!("client  new        {}", system("client", 1)),
                format!("old     removed    {}", system("old", 1)),
            ]
        );
        assert_eq!(
            printed(&declared[..1], None),
            [format!("a  new        {}", system("a", 1))]
        );
    }

    // On the machine that bears its name a darwin host is unchanged when the machine runs its
    // system, changes when it runs another, and is new when it runs none; on any other machine
    // it has no line.
    #[test]
    fn darwin_host_is_planned_on_itself_alone() {
        let laptop: Name = "laptop".parse().expect("a name");
        let declared = system("laptop", 2);
        let runs = |version| PathBuf::from(system("laptop", version).store_path());
        let change = |nodename, running: Option<PathBuf>| {
            darwin_change(&laptop, nodename, running.as_deref(), declared.store_path())
        };
        assert_eq!(change("laptop", Some(runs(2))), Some(Change::Unchanged));
        assert_eq!(change("Laptop.local", Some(runs(1))), Some(Change::Changes));
        assert_eq!(change("laptop", None), Some(Change::New));
        for nodename in ["dev", "laptop-2", "mac.laptop", ""] {
            assert_eq!(change(nodename, Some(runs(2))), None, "{nodename}");
        }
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
        assert_eq!(ExitCode::from(Outcome::Failed), ExitCode::FAILURE);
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
        assert_eq!(ExitCode::from(Outcome::Converging), ExitCode::SUCCESS);
        recorded.fold(vec![], vec![status(14, B, 2, Ok(()))]);
        assert_eq!(recorded.report.outcome(), Outcome::Converged);
        assert_eq!(ExitCode::from(Outcome::Interrupted), ExitCode::from(130));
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
            Outcome::Converging
        );
        assert_eq!(started.elapsed(), QUIET / 2 + QUIET);
    }

    // A belmont built outside the flake has no pin, and a declaration whose cluster.lock lacks the
    // belmont pin refuses before anything is evaluated, leaving cluster.lock as it was.
    #[tokio::test]
    async fn a_belmont_without_a_pin_refuses_and_writes_nothing() {
        let infra = tempfile::tempdir().expect("a directory");
        let dir = infra.path().join("clusters/dev");
        fs_err::create_dir_all(&dir).expect("the cluster");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/lock/tests/fixture");
        fs_err::copy(
            fixture.join("clusters/dev/cluster.toml"),
            dir.join("cluster.toml"),
        )
        .expect("the declaration");
        let locked = fs_err::read_to_string(fixture.join("clusters/dev/cluster.lock"))
            .expect("the fixture's lock");
        let start = locked
            .find("[pins.\"github:012-dev/belmont\"]")
            .expect("the pin");
        let end = start + locked[start..].find("\n\n").expect("its end") + 2;
        let without = format!("{}{}", &locked[..start], &locked[end..]);
        fs_err::write(dir.join("cluster.lock"), &without).expect("the lock");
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
        let refused = run(&settings, options).await.expect_err("no pin");
        assert!(format!("{refused:#}").contains("no pin"), "{refused:#}");
        assert_eq!(
            fs_err::read_to_string(dir.join("cluster.lock")).expect("the lock"),
            without
        );
    }
}
