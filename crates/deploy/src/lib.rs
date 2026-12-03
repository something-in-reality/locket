//! `locket diff`, `locket deploy` and `locket status`: the deploy pipeline, and what it prints.
//!
//! [`run`] runs `diff` or `deploy` ([`Verb`]): two independent sections, the machines and the
//! accounts, each planned and printed; `deploy` then asks once whether to make the changes,
//! unless told not to ask, and publishes each. A failure of one section is reported and the
//! other runs on, and the exit status says whether either failed. [`status::run`] prints the
//! hosts' table from the log. [`reach`] is how every verb reaches the locket, [`layout`] how
//! lines fit a terminal, and [`shell`] how a failure prints.
//!
//! The accounts section ([`Accounts`]) needs the root seed and `accounts/` alone: it plans what
//! each account holds against its declaration and makes the changes, before the machines' are
//! published.
//!
//! The machines section is these steps, each a type made only from the one before.
//!
//! - [`Context::observe`] → [`Observed`] and [`Context`]: what was read, by I/O alone, and what
//!   acting on the plan takes; nothing changed. It evaluates the system of every host, of either
//!   class, to its derivation and adds the closure of each derivation the newest `Declaration`
//!   does not name to a store in memory; folds the log; checks the hosts' credentials
//!   ([`checked`]); and on a Mac finds its guests whose disk is absent.
//! - [`Plan::new`] → [`Plan`]: what was decided, from what was read against the log's folds, or
//!   a [`Refusal`]. The plan prints one line per host against the newest `Declaration` the log
//!   holds ([`report::planned`]), the Mac's with its host name where it names another host.
//!   `diff` ends there; `deploy` acts through a [`Publisher`].
//! - [`Plan::realise`]: what this machine builds of the plan is built before either section
//!   changes anything ([`create::realise`]): this Mac's system, and the image of each guest it
//!   creates and of each cloud host whose instance the accounts section creates. A
//!   failure stops the run with nothing changed. A system a builder host builds is built after
//!   the `Declaration` is appended; the plan has evaluated it and refused a builder that runs no
//!   system with the role, and its build's failure is a record.
//! - [`Plan::create`] → [`Created`]: every absent machine this run can make exists
//!   ([`create`]): this Mac switched while the log holds no `Status` of it or its host name names
//!   another host, its system setting the name, and each absent guest of it written. A `Created`
//!   holds the log's folds: the plan's, or, when the log did not answer the plan, as on a first
//!   run whose log lives in a guest yet to exist, folded once it answers.
//! - [`Created::publish`]: serves the closures and appends a `Declaration` conditional on the one
//!   the plan read; an error before the append leaves the log as it was. Then it waits until an
//!   object host holds every closure the record names, and follows the locket
//!   ([`report::follow`]) until every host it waits for runs its system or has failed, or until
//!   nothing has been heard for [`QUIET`]. It waits for each host the plan names changed or new,
//!   and each unchanged host that runs another system than its own as the plan is read. A Mac
//!   other than this one whose process has yet to report is left, its line naming
//!   `locket deploy` on it.
//!
//! Standard output holds each section's heading, one [`Line`] per host, resource and event,
//! the plan's totals in words, the [`Live`] lines of work in progress, and under `deploy` one line
//! of what the run did; standard error holds what the run does between them. A host's plan line
//! says what changes ([`SystemConfiguration::changes`]) and its system's short hash.

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anstream::{eprintln, print, println};
use anyhow::{Context as _, Result, anyhow};
use declaration::{Class, MEMBERSHIP, Membership, Secret};
use futures_util::future::{join_all, select_ok, try_join_all};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use identity::{EndpointId, Host, Id, Name, RelayUrl, Root, Seed};
use iroh::protocol::Router;
use iroh_blobs::api::TempTag;
use log::{Batch, Log, Record};
use nix::{Daemon, Derivation, System};
use object::Store;
use protocol::fold::Ref;
use protocol::{Build, Change, Closure, Declaration, Diagnostic, Folds, Outcome};
use tokio::sync::oneshot;

use build::{Evaluate, Requirements, SystemConfiguration};

use crate::create::Disks;
use crate::credentials::{Credentials, Held};
use crate::layout::{Count, Layout, Mark};
use crate::live::Live;
use crate::mac::Mac;
use crate::reach::{Reach, warn_skipped};
use crate::report::{Against, Diagnostics, Followed, Machines, Report, Summary};

mod accounts;
pub mod create;
mod credentials;
pub mod job;
pub mod layout;
mod live;
#[cfg(test)]
mod locket;
mod mac;
pub mod reach;
mod report;
pub mod shell;
pub mod status;

use accounts::Accounts;

/// How long an object host has to take the closures a `Declaration` names.
const HOLD: Duration = Duration::from_secs(300);

/// How long `deploy` follows the locket with nothing heard before it ends: longer than a host
/// takes to fall back from a system that fails at boot, three boots of it and one of the system
/// before.
pub(crate) const QUIET: Duration = Duration::from_mins(10);

/// The exit code of an `deploy` an interrupt ended: 128 and `SIGINT`.
const INTERRUPTED: u8 = 130;

/// The exit code of an `deploy` that ended with hosts still on their way: `EX_TEMPFAIL`.
const UNFINISHED: u8 = 75;

/// The exit code of a `deploy` that cannot ask its question: a usage error.
const USAGE: u8 = 2;

/// The verb [`run`] runs: `diff`, which prints the plans, or `deploy`, which prints and publishes
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// Print the plans, and change nothing: `locket diff`.
    Diff,
    /// Print and publish the plans: `locket deploy`, which asks first where `ask` holds and the
    /// plans change something, and where a host reboots ([`SystemConfiguration::reboots`]) and
    /// `reboot` does not hold.
    Deploy {
        /// Whether to ask before changing anything.
        ask: bool,
        /// Whether hosts reboot without the question.
        reboot: bool,
    },
}

impl Verb {
    /// Returns whether the verb asks before it makes the changes, where the plans change
    /// something as `changes` says and reboot a host as `reboots` says: `deploy` asks where it
    /// is told to and something changes, and where a host reboots and it is not told to reboot,
    /// `--yes` or not.
    fn asks(self, changes: bool, reboots: bool) -> bool {
        match self {
            Verb::Deploy { ask, reboot } => (ask && changes) || (reboots && !reboot),
            Verb::Diff => false,
        }
    }
}

/// The file a run writes when it changes: the lock of the locket's flake inputs, at `path`,
/// which the locket's directory names `name`, with its bytes before the run.
#[derive(Debug)]
struct Written {
    path: PathBuf,
    name: PathBuf,
    before: Option<Vec<u8>>,
}

impl Written {
    /// Returns the lock of the locket whose file is `file`, in the directory `top`, as it is.
    fn new(top: &Path, file: &Path) -> Self {
        let path = declaration::lock(file);
        Written {
            name: path.strip_prefix(top).unwrap_or(&path).to_owned(),
            before: fs_err::read(&path).ok(),
            path,
        }
    }

    /// Returns `diff`'s closing line: the lock when its bytes changed, or `None` when the run
    /// wrote none.
    fn wrote(&self) -> Option<String> {
        let after = fs_err::read(&self.path).ok();
        (self.before != after).then(|| format!("wrote {}", self.name.display()))
    }
}

/// Runs `verb` in the directory `infrastructure` under the key `root` over the locket
/// `declared` names, its name and file, or none: plans both sections at once, prints them, and
/// under [`Verb::Deploy`] publishes each. A chain that holds no locket has an empty machines
/// section. Returns the run's exit code: a failure unless both sections succeed.
pub async fn run(
    infrastructure: &Path,
    declared: Option<(Name, PathBuf)>,
    root: &Seed<Root>,
    verb: Verb,
) -> ExitCode {
    let layout = Layout::stdout();
    let written = declared
        .as_ref()
        .map(|(_, file)| Written::new(infrastructure, file));
    let live = Live::new(&layout);
    let accounts = |hosts| Accounts::plan(infrastructure, root, hosts, None, &layout, &live);
    let (declaration, reach, mut daemon) = match open(declared.as_ref(), root).await {
        Ok(Some(opened)) => opened,
        Ok(None) => {
            let accounts = accounts(None).await;
            let sections =
                sections::<Publishing<'_, '_>>(Ok(None), accounts, &written, verb, layout, &live);
            return sections.await.0;
        }
        Err(error) => {
            let accounts = accounts(None).await;
            let sections =
                sections::<Publishing<'_, '_>>(Err(error), accounts, &written, verb, layout, &live);
            return sections.await.0;
        }
    };
    let applied = reach.close_after(async {
        let flake = build::Flake::new(&mut daemon, &declaration, infrastructure)
            .await
            .context("failed to lock the locket's flake and add it to the store");
        let declaration = &declaration;
        let flake = match flake {
            Ok(flake) => flake,
            Err(error) => {
                let accounts = accounts(None).await;
                let sections = sections::<Publishing<'_, '_>>(
                    Err(error),
                    accounts,
                    &written,
                    verb,
                    layout,
                    &live,
                );
                return sections.await.0;
            }
        };
        let credentials = Credentials::new(declaration, root, reach.endpoint().clone());
        let disks = Disks::new(&flake, root);
        let nodename = mac::nodename();
        let mac = Mac::find(&disks, &nodename);
        if mac.is_none() && cfg!(target_os = "macos") {
            eprintln!(
                "this Mac matches no declared host (host name `{nodename}`); the Mac is left as \
                 it is"
            );
        }
        // The accounts section plans once the hosts have evaluated, and the machines section
        // checks credentials once it knows the cloud hosts the accounts section creates.
        let (requires, required) = oneshot::channel::<accounts::Required>();
        let (creates, created) = oneshot::channel();
        let accounts = async {
            let required = required.await;
            let hosts = required.as_ref().ok().map(|required| accounts::Evaluated {
                locket: declaration,
                records: &required.records,
                requirements: &required.requirements,
            });
            let accounts =
                Accounts::plan(infrastructure, root, hosts, Some(&disks), &layout, &live).await;
            let cloud = accounts.as_ref().map(Accounts::created);
            creates.send(cloud.unwrap_or_default()).ok();
            accounts
        };
        let created = async { created.await.unwrap_or_default() };
        let machines = async {
            let (observed, context) = Context::observe(
                declaration,
                &reach,
                &flake,
                mac,
                &credentials,
                requires,
                created,
                &mut daemon,
                &layout,
                &live,
            )
            .await?;
            Ok::<_, anyhow::Error>(Some((context.plan(observed)?, context)))
        };
        let (machines, accounts) = tokio::join!(machines, accounts);
        let machines = machines.map(|planned| {
            planned.map(|(plan, context)| {
                let disks = &disks;
                let (layout, live) = (&layout, &live);
                let publishing = Publishing {
                    context,
                    disks,
                    layout,
                    live,
                };
                (plan, publishing)
            })
        });
        sections(machines, accounts, &written, verb, layout, &live)
            .await
            .0
    });
    applied.await
}

/// Opens the locket `declared` names, its name and directory, under `root`: its declaration,
/// the locket its flake locks, the local nix daemon, and the locket's endpoint; `None` when
/// no locket is declared.
async fn open(
    declared: Option<&(Name, PathBuf)>,
    root: &Seed<Root>,
) -> Result<Option<(declaration::Locket, Reach, Daemon)>> {
    let Some((_, dir)) = declared else {
        return Ok(None);
    };
    let declaration = declaration::Locket::open(dir, root)
        .with_context(|| format!("failed to read the locket in `{}`", dir.display()))?;
    let installed = Membership::read(MEMBERSHIP)?;
    held(installed.as_ref(), &declaration.membership())?;
    let daemon = Daemon::connect(Daemon::SOCKET).await.with_context(|| {
        format!(
            "failed to connect to the nix daemon at `{}`",
            Daemon::SOCKET
        )
    })?;
    let endpoint = reach::endpoint(&declaration.membership());
    let reach = Reach::declared(&declaration, root, endpoint).await?;
    Ok(Some((declaration, reach, daemon)))
}

/// Refuses `declared`, the membership the declaration gives its hosts, when `installed`, this
/// machine's membership, is of the same locket and pins another relay: moving the relay is not
/// built. A machine of no locket holds nothing.
fn held(installed: Option<&Membership>, declared: &Membership) -> Result<(), Refusal> {
    let Some(installed) = installed.filter(|installed| installed.name() == declared.name()) else {
        return Ok(());
    };
    let (installed, declared) = (installed.locket(), declared.locket());
    if installed.relay() != declared.relay() {
        return Err(Refusal::Relay {
            declared: declared.relay().cloned(),
            installed: installed.relay().cloned(),
        });
    }
    Ok(())
}

/// What `diff` and `deploy` refuse before they change anything.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The declaration against the log's newest `Declaration`: a move of the log before both of
    /// its hosts reported ([`protocol::Error::Unreported`]), builds assigned to a builder that
    /// runs no system with the role ([`protocol::Error::Unbuilt`]), or builds its topology
    /// refuses.
    #[error(transparent)]
    Declaration(#[from] protocol::Error),
    /// The declaration's relay differs from the one this machine's membership of the same
    /// locket pins; `None` is n0's.
    #[error(
        "relay {} differs from {}, which this machine's membership pins at `{MEMBERSHIP}`; \
         moving the relay is not built",
        relay(.declared.as_ref()),
        relay(.installed.as_ref())
    )]
    Relay {
        /// The declaration's relay.
        declared: Option<RelayUrl>,
        /// The membership's relay.
        installed: Option<RelayUrl>,
    },
    /// Another `deploy` appended a `Declaration` after the one the plan read.
    #[error("superseded by another deploy")]
    Superseded,
    /// The log answered once the plan was made, against nothing, holding a `Declaration`.
    #[error(
        "the log answered once the plan was made, holding a `Declaration` the plan did not read; \
         deploy again"
    )]
    Unread,
    /// The plans change something and standard input is no terminal to ask at.
    #[error("standard input is not a terminal")]
    Unasked {
        /// The flags that deploy without the question, as help.
        help: &'static str,
    },
}

impl Refusal {
    /// Returns what the refusal's reader can do, which [`shell::failed`] prints after it.
    #[must_use]
    pub fn help(&self) -> Option<&'static str> {
        match self {
            Refusal::Superseded => Some("run `locket diff` again"),
            Refusal::Unasked { help } => Some(help),
            Refusal::Declaration(_) | Refusal::Relay { .. } | Refusal::Unread => None,
        }
    }
}

/// Returns `relay` as a refusal names it: in backticks, or n0's.
fn relay(relay: Option<&RelayUrl>) -> String {
    relay.map_or(String::from("n0's"), |relay| format!("`{relay}`"))
}

/// Returns `result`'s value, or reports its error as `section`'s and adds `section` to `failed`.
fn reported<T>(
    section: &'static str,
    result: Result<T>,
    failed: &mut BTreeSet<&'static str>,
) -> Option<T> {
    result
        .inspect_err(|error| {
            shell::failed(&format!("{section}: "), error);
            failed.insert(section);
        })
        .ok()
}

/// Prints the plans of `machines`, `None` when no locket is declared, and `accounts`, each its
/// section's or why it has none, laid out for `layout`, a blank line between them. Under
/// [`Verb::Diff`], names the lock when it differs from `written`, the locket's lock with its
/// bytes before the run. Under [`Verb::Deploy`], builds what this machine builds of the
/// machines through its [`Publisher`], with the cloud hosts whose instance the accounts section
/// creates, stopping with nothing changed when that fails; then publishes the accounts, then the
/// machines. A failure of one section is reported and the other runs on. Returns the run's exit
/// code, the machines' when it is a failure, as an interrupt's, and otherwise a failure when
/// either section failed, with the [`Summary`] it prints.
async fn sections<P: Publisher>(
    machines: Result<Option<(Plan, P)>>,
    accounts: Result<Accounts<'_>>,
    written: &Option<Written>,
    verb: Verb,
    layout: Layout,
    live: &Live,
) -> (ExitCode, Summary) {
    let mut failed = BTreeSet::new();
    let machines = reported("machines", machines, &mut failed);
    let accounts = reported("accounts", accounts, &mut failed);
    let sections = machines
        .as_ref()
        .map(|machines| machines.as_ref().map(|(plan, _)| plan.section()));
    let resources = accounts
        .as_ref()
        .map(|accounts| (accounts.render(&layout), accounts.count()));
    let hosts = sections
        .as_ref()
        .and_then(|machines| machines.as_ref().map(Machines::count));
    let counts = hosts.iter().chain(resources.iter().map(|(_, count)| count));
    let changes = counts
        .flat_map(|count| [Mark::New, Mark::Change, Mark::Remove].map(|mark| count.of(mark)))
        .sum::<usize>()
        > 0;
    print!(
        "{}",
        report::plans(sections.as_ref().map(Option::as_ref), resources, &layout)
    );
    for note in machines.iter().flatten().flat_map(|(plan, _)| plan.notes()) {
        eprintln!("{note}");
    }
    if accounts.as_ref().is_some_and(Accounts::failed) {
        failed.insert("accounts");
    }
    let machines = machines.flatten();
    if verb == Verb::Diff {
        if let Some(line) = written.as_ref().and_then(Written::wrote) {
            eprintln!("{line}");
        }
        let code = if failed.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
        let summary = Summary {
            failed,
            ..Summary::default()
        };
        return (code, summary);
    }
    let reboots: Vec<&Name> = (machines.iter())
        .flat_map(|(plan, _)| &plan.reboots)
        .collect();
    if verb.asks(changes, !reboots.is_empty()) {
        match ask(&reboots).await {
            Ok(true) => {}
            Ok(false) => {
                eprintln!("deploy cancelled");
                return (ExitCode::FAILURE, Summary::default());
            }
            Err(error) => {
                shell::failed("", &error);
                return (ExitCode::from(USAGE), Summary::default());
            }
        }
    }
    println!();
    let mut summary = Summary::default();
    let mut machines = machines;
    if let Some((plan, publisher)) = &mut machines {
        let created = accounts.as_ref().map(Accounts::created).unwrap_or_default();
        let realised = publisher.realise(plan, &created).await;
        if reported("machines", realised, &mut failed).is_none() {
            summary.failed.clone_from(&failed);
            println!("{summary}");
            return (ExitCode::FAILURE, summary);
        }
    }
    let restarted = accounts
        .as_ref()
        .map(Accounts::restarted)
        .unwrap_or_default();
    if let Some(accounts) = accounts {
        let published = accounts.publish(&layout, live).await;
        let published = reported("accounts", published, &mut failed);
        summary.changes = published.unwrap_or_default();
    }
    let code = match machines {
        Some((plan, publisher)) => {
            let published = publisher.publish(plan, &restarted).await;
            reported("machines", published, &mut failed)
        }
        None => None,
    };
    let code = code.map(|(code, hosts)| {
        summary.hosts = hosts;
        code
    });
    summary.failed.clone_from(&failed);
    println!("{summary}");
    let code = match code {
        Some(code) if code != ExitCode::SUCCESS => code,
        _ if !failed.is_empty() => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    };
    (code, summary)
}

/// Asks on standard error whether to make the changes printed above, rebooting each host of
/// `reboots`, and reads the answer from standard input: `y` or `yes`, in any case, makes them.
///
/// # Errors
///
/// Standard input not a terminal, which cannot answer, and the answer failing to read.
async fn ask(reboots: &[&Name]) -> Result<bool> {
    let (question, help) = if reboots.is_empty() {
        (
            String::from("make these changes?"),
            "pass `--yes` to deploy without the question",
        )
    } else {
        let hosts: Vec<String> = reboots.iter().map(|host| format!("`{host}`")).collect();
        (
            format!("make these changes, rebooting {}?", hosts.join(", ")),
            "pass `--yes --reboot` to deploy and reboot without the question",
        )
    };
    let read = tokio::task::spawn_blocking(move || {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            return Err(Refusal::Unasked { help }.into());
        }
        anstream::eprint!("{question} [y/N] ");
        let mut answer = String::new();
        stdin
            .read_line(&mut answer)
            .context("failed to read the answer")?;
        Ok(matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    });
    read.await?
}

/// What the machines section does once `deploy` makes the changes: builds what this machine
/// builds of the plan, then makes the absent machines and publishes the plan.
trait Publisher {
    /// Builds what this machine builds of `plan`, with `created`, the cloud hosts whose instance
    /// the accounts section creates, before anything changes.
    async fn realise(&mut self, plan: &Plan, created: &BTreeSet<Name>) -> Result<()>;

    /// Makes the absent machines and publishes `plan`, waiting for a store host to answer when
    /// the accounts section `restarted` one; returns the section's exit code and how each host
    /// ended.
    async fn publish(self, plan: Plan, restarted: &BTreeSet<Name>) -> Result<(ExitCode, Count)>;
}

/// The machines section's [`Publisher`] on this machine: what acting on the plan takes, the
/// disks it writes images with, and where it prints.
struct Publishing<'a, 'b> {
    context: Context<'a>,
    disks: &'b Disks<'b>,
    layout: &'b Layout,
    live: &'b Live,
}

impl Publisher for Publishing<'_, '_> {
    /// Builds through the context ([`Plan::realise`]).
    async fn realise(&mut self, plan: &Plan, created: &BTreeSet<Name>) -> Result<()> {
        (plan.realise(
            &mut self.context,
            self.disks,
            created,
            self.layout,
            self.live,
        ))
        .await
    }

    /// Makes the absent machines ([`Plan::create`]) and publishes ([`Created::publish`]) until
    /// an interrupt.
    async fn publish(self, plan: Plan, restarted: &BTreeSet<Name>) -> Result<(ExitCode, Count)> {
        let created = plan.create(self.context, self.layout, self.live).await?;
        let interrupt = tokio::signal::ctrl_c();
        (created.publish(self.layout, self.live, interrupt, restarted)).await
    }
}

/// What the machines section decided before it changes anything: the `Declaration` it appends
/// and what it is read against, this Mac's darwin host, and the guests this Mac creates.
/// [`Plan::section`] is what the section shows of it.
#[derive(Debug)]
struct Plan {
    /// The locket's name.
    locket: Name,
    /// The name of the log's host.
    log: Name,
    against: Against,
    record: Declaration,
    /// This Mac's darwin host.
    mac: Option<Name>,
    /// This Mac's host name, when it names no declared host and the Mac is taken for the one
    /// darwin host declared, whose system sets the name.
    unnamed: Option<String>,
    /// The guests of this Mac whose disk is absent, which it creates.
    guests: BTreeSet<Name>,
    /// What changes on each host whose system changes, where both systems' configurations read:
    /// [`SystemConfiguration::changes`].
    changes: BTreeMap<Name, Vec<String>>,
    /// Each host whose switch reboots it: [`SystemConfiguration::reboots`].
    reboots: BTreeSet<Name>,
    /// What each NixOS host but those this `deploy` creates, the guests this Mac creates and the
    /// cloud hosts the accounts section creates, holds of its credential
    /// ([`Credentials::check`]).
    credentials: BTreeMap<Name, Held>,
    /// What each host requires of the locket, as its system evaluates.
    requirements: BTreeMap<Name, Requirements>,
    /// The secret files of modules and users no host of the locket reads.
    unread: Vec<Secret>,
    /// The entries beside the locket's file no locket of its chain names
    /// ([`declaration::Locket::unnamed`]).
    unnamed_files: Vec<PathBuf>,
}

impl Plan {
    /// Returns a note for each host whose switch reboots it, which `deploy` asks for unless given
    /// `--reboot`, for each name `locket.secrets` gives a host's users that one of them has no
    /// file of, for each secret file no host reads, and for each entry nothing names.
    fn notes(&self) -> impl Iterator<Item = String> {
        let missing = self.requirements.iter().flat_map(|(host, requirements)| {
            let secrets = &requirements.secrets;
            secrets.opened.users.iter().flat_map(move |(user, opened)| {
                secrets
                    .named
                    .iter()
                    .filter(|name| !opened.contains_key(*name))
                    .map(move |name| {
                        format!(
                            "note: user `{user}` of host `{host}` has no secret `{name}`, which \
                             `locket.secrets` names; seal `users/{user}/secrets/{name}.secret`"
                        )
                    })
            })
        });
        let unread = self.unread.iter().map(|secret| {
            format!(
                "note: secret `{secret}` is read by no host of locket `{}`",
                self.locket
            )
        });
        let unnamed = (self.unnamed_files.iter())
            .map(|path| format!("note: nothing names `{}`", path.display()));
        let reboots = self.reboots.iter().map(|host| {
            format!(
                "note: host `{host}` reboots into its new system, whose filesystems change; \
                 `deploy` asks first, with `--yes` too, unless given `--reboot`"
            )
        });
        reboots.chain(missing).chain(unread).chain(unnamed)
    }

    /// Returns what the machines section shows of the plan: the locket, the log's host, what the
    /// plan is read against, and each host's line ([`report::planned`]), this Mac's with its host
    /// name and the host's where they differ.
    fn section(&self) -> Machines<'_> {
        let newest = self.against.newest().map(|newest| &newest.payload);
        let hosts = self.record.plan(newest).into_iter();
        let lines = hosts
            .map(|(host, _, change, system)| {
                let guest = self.guests.contains(&host);
                let changes = self.changes.get(&host).map(Vec::as_slice);
                let credential = self.credentials.get(&host);
                let line = report::planned(&host, change, &system, guest, changes, credential);
                match &self.unnamed {
                    Some(nodename) if self.mac.as_ref() == Some(&host) => {
                        report::renamed(line, nodename, &host)
                    }
                    _ => line,
                }
            })
            .collect();
        Machines {
            locket: &self.locket,
            log: &self.log,
            against: &self.against,
            lines,
        }
    }
}

/// What the machines section acts through once its plan is answered: the locket and its log,
/// the local nix daemon, the closures held in memory and the builds of the newest `Declaration`
/// the plan keeps,
/// this Mac as its darwin host, the hosts' credentials, and the log's folds when the log answered
/// the plan.
struct Context<'a> {
    declaration: &'a declaration::Locket,
    reach: &'a Reach,
    credentials: &'a Credentials<'a>,
    daemon: &'a mut Daemon,
    store: Store,
    held: Vec<TempTag>,
    reused: Vec<Build>,
    mac: Option<Mac<'a>>,
    log: Log,
    folds: Option<Folds>,
}

impl<'a> Context<'a> {
    /// Evaluates every host of `declaration` and the locket's own modules through `evaluate`,
    /// the locket's flake, and folds the log, and sends the records the locket's modules state
    /// and what each host requires of the accounts through `requires`; then adds the closure of
    /// each host whose system the log's newest `Declaration` does not build ([`reuse`]) to a
    /// store in memory through `daemon`, reads the configurations of each host whose system
    /// changes, finds the guests of `mac`, this Mac, whose disk is absent, and checks the
    /// credential of each host [`checked`] gives, but those and the cloud hosts `created` gives,
    /// whose instances the accounts section creates ([`Credentials::check`]). Returns what was
    /// read, from which [`Plan::new`] decides, and what acting on the plan takes.
    ///
    /// # Errors
    ///
    /// A host or the locket's modules failing to evaluate, a closure failing to add, and the log
    /// refusing the fold of skipped declarations.
    #[expect(
        clippy::too_many_arguments,
        reason = "the plan's inputs, each from another part of `run`"
    )]
    async fn observe(
        declaration: &'a declaration::Locket,
        reach: &'a Reach,
        evaluate: &impl Evaluate,
        mac: Option<Mac<'a>>,
        credentials: &'a Credentials<'a>,
        requires: oneshot::Sender<accounts::Required>,
        created: impl Future<Output = BTreeSet<Name>>,
        daemon: &'a mut Daemon,
        layout: &Layout,
        live: &Live,
    ) -> Result<(Observed, Context<'a>)> {
        let store = Store::memory(reach.endpoint());
        let (log, _) = reach.log();
        let log_host = declaration.topology().roles().log().clone();
        let ids = declaration.topology().hosts();
        let names: Vec<layout::Name> = ids
            .keys()
            .map(|host| layout::Name::from(host.as_str()))
            .collect();
        let table = layout.table(&names);
        let nodename = mac::nodename();
        let guests: BTreeSet<Name> = mac
            .iter()
            .flat_map(Mac::guests)
            .filter(|guest| !build::disk(guest.name()).exists())
            .map(|guest| guest.name().clone())
            .collect();
        // Hosts evaluate at once, and the log folds and the credentials are checked beside them.
        let evaluating = async {
            let evaluated = stream::iter(ids)
                .map(|(host, &id)| async move {
                    let _bar = live.bar(table, &layout::Name::from(host.as_str()), "evaluating");
                    let declared = declaration.host(host)?;
                    let (derivation, requirements) =
                        tokio::join!(evaluate.system(declared), evaluate.requirements(declared));
                    let derivation =
                        derivation.with_context(|| format!("failed to evaluate host `{host}`"))?;
                    let requirements = requirements.with_context(|| {
                        format!("failed to evaluate what host `{host}` requires")
                    })?;
                    let builder =
                        build::builder(declaration, declared).map(|builder| ids[builder.name()]);
                    Ok::<_, anyhow::Error>((host, id, builder, derivation, requirements))
                })
                .buffered(ids.len());
            evaluated.try_collect::<Vec<_>>().await
        };
        let folding = async {
            let folded = match Folds::fold(&log).await {
                Ok(folds) => Some(folds),
                // The plan is read against nothing; its first line says the log did not answer.
                Err(error) if error.is_timeout() => None,
                Err(error) => {
                    let error = anyhow::Error::from(error);
                    return Err(
                        error.context(format!("failed to read the log of host `{log_host}`"))
                    );
                }
            };
            if folded.is_some() {
                warn_skipped(&log, &log_host).await?;
            }
            Ok::<_, anyhow::Error>(folded)
        };
        let checking = async {
            let created: BTreeSet<Name> = guests.iter().cloned().chain(created.await).collect();
            credentials.check(&checked(declaration, &created)).await
        };
        let records = async {
            evaluate
                .records()
                .await
                .context("failed to evaluate the locket's modules")
        };
        let (evaluated, records, folded) = tokio::try_join!(evaluating, records, folding)?;
        let requirements = evaluated
            .iter()
            .map(|(host, .., requirements)| ((*host).clone(), requirements.accounts.clone()));
        // The accounts section, which waits for these, has ended when it no longer receives.
        requires
            .send(accounts::Required {
                records,
                requirements: requirements.collect(),
            })
            .ok();
        let checked = checking.await;
        let newest = (folded.as_ref()).and_then(|folds| {
            folds
                .borrow()
                .declaration()
                .map(|newest| newest.payload.clone())
        });
        // A host whose system the newest declaration names keeps that build, which the store
        // hosts hold; the closure of any other is added to the store, in order, through the one
        // daemon.
        let mut hosts = Vec::new();
        let mut held = Vec::new();
        let mut reused = Vec::new();
        let mut configurations = BTreeMap::new();
        for (host, id, builder, derivation, required) in evaluated {
            let named = newest.as_ref().and_then(|newest| newest.builds().get(&id));
            let build = match reuse(named, &derivation, builder) {
                Some(build) => {
                    reused.push(build.clone());
                    build
                }
                None => {
                    let (build, tag) = add(&store, derivation, builder, daemon)
                        .await
                        .with_context(|| format!("failed to add host `{host}` to the store"))?;
                    held.push(tag);
                    build
                }
            };
            // A change whose systems do not read is shown without what it changes.
            if let Some(named) = named.filter(|named| named.system() != build.system()) {
                let held = SystemConfiguration::of_derivation(named.derivation.drv_path(), daemon);
                let held = held.await;
                let declared =
                    SystemConfiguration::of_derivation(build.derivation.drv_path(), daemon);
                if let (Ok(Some(held)), Ok(Some(declared))) = (held, declared.await) {
                    configurations.insert(host.clone(), (held, declared));
                }
            }
            hosts.push((host.clone(), id, build, required));
        }
        let observed = Observed {
            hosts,
            configurations,
            credentials: checked,
            mac: mac.as_ref().map(|mac| mac.host().name().clone()),
            unnamed: mac
                .as_ref()
                .filter(|mac| !mac.named())
                .map(|_| nodename.clone()),
            guests,
            unnamed_files: declaration.unnamed()?,
        };
        let context = Context {
            declaration,
            reach,
            credentials,
            daemon,
            store,
            held,
            reused,
            mac,
            log,
            folds: folded,
        };
        Ok((observed, context))
    }

    /// Decides the plan from `observed` against the log's folds, when the log answered
    /// ([`Plan::new`]).
    ///
    /// # Errors
    ///
    /// What [`Plan::new`] refuses.
    fn plan(&self, observed: Observed) -> Result<Plan, Refusal> {
        let folds = self.folds.as_ref().map(Folds::borrow);
        Plan::new(self.declaration, folds.as_ref(), observed)
    }
}

/// Returns the hosts of `declaration` whose credential `deploy` checks: each but `created`, the
/// hosts this run creates, whose credential their image or disk holds as declared.
fn checked(declaration: &declaration::Locket, created: &BTreeSet<Name>) -> Vec<Name> {
    let hosts = declaration.hosts().map(declaration::Host::name);
    hosts
        .filter(|host| !created.contains(*host))
        .cloned()
        .collect()
}

/// What the machines section reads before it decides, by I/O alone ([`Context::observe`]).
#[derive(Debug)]
struct Observed {
    /// Each host evaluated, with its id, its build, kept from the newest `Declaration` or added,
    /// and what it requires of the locket.
    hosts: Vec<(Name, Id<Host>, Build, Requirements)>,
    /// The configurations of the system the newest `Declaration` names for each host whose
    /// system changes and of the one declared, where both read.
    configurations: BTreeMap<Name, (SystemConfiguration, SystemConfiguration)>,
    /// What each host [`checked`] gives holds of its credential.
    credentials: BTreeMap<Name, Held>,
    /// This Mac's darwin host.
    mac: Option<Name>,
    /// This Mac's host name, when it names no declared host.
    unnamed: Option<String>,
    /// The guests of this Mac whose disk is absent.
    guests: BTreeSet<Name>,
    /// The entries beside the locket's file no locket of its chain names.
    unnamed_files: Vec<PathBuf>,
}

impl Plan {
    /// Decides the plan of `locket` from `observed`, against `folds`, the log's folds when it
    /// answered: the `Declaration` of the observed builds, what changes on each host whose
    /// system changes and whether its switch reboots it, and each secret no host reads.
    ///
    /// # Errors
    ///
    /// [`Refusal::Declaration`]: a move of the log before both of its hosts reported
    /// ([`Ref::kept`]), builds assigned to a builder that runs no system with the role
    /// ([`protocol::Topology::building`]), and builds the topology refuses.
    fn new(
        locket: &declaration::Locket,
        folds: Option<&Ref<'_>>,
        observed: Observed,
    ) -> Result<Plan, Refusal> {
        let against = match folds {
            Some(folds) => Against::Newest(folds.declaration().cloned()),
            None => Against::Nothing,
        };
        if let Some(folds) = folds {
            folds.kept(locket.topology())?;
            if let Some(newest) = folds.declaration() {
                let assigned = locket
                    .hosts()
                    .filter_map(|host| {
                        let builder = build::builder(locket, host)?;
                        Some((host.name().clone(), builder.name().clone()))
                    })
                    .collect();
                newest.payload.topology().building(&assigned)?;
            }
        }
        let Observed {
            hosts,
            configurations,
            credentials,
            mac,
            unnamed,
            guests,
            unnamed_files,
        } = observed;
        let mut builds = BTreeMap::new();
        let mut read = BTreeSet::new();
        let mut requirements = BTreeMap::new();
        for (host, id, build, required) in hosts {
            let sealed = required.secrets.opened.sealed();
            read.extend(sealed.map(|secret| secret.associated_data[0].clone()));
            requirements.insert(host, required);
            builds.insert(id, build);
        }
        let reboots = (configurations.iter())
            .filter(|(_, (held, declared))| held.reboots(declared))
            .map(|(host, _)| host.clone())
            .collect();
        let changes = (configurations.into_iter())
            .map(|(host, (held, declared))| (host, held.changes(&declared)))
            .collect();
        Ok(Plan {
            locket: locket.name().clone(),
            log: locket.topology().roles().log().clone(),
            against,
            record: Declaration::new(locket.topology().clone(), builds)?,
            mac,
            unnamed,
            guests,
            changes,
            reboots,
            credentials,
            unread: (locket.secrets().iter())
                .filter(|secret| !read.contains(&secret.to_string()))
                .cloned()
                .collect(),
            requirements,
            unnamed_files,
        })
    }
}

impl Plan {
    /// Builds through `context` what this machine builds of the plan, before anything changes
    /// ([`create::realise`]): this Mac's system, and the images of the guests it creates and of
    /// `created`, the cloud hosts whose instance the accounts section creates, with `disks`.
    ///
    /// # Errors
    ///
    /// What [`create::realise`] returns.
    async fn realise(
        &self,
        context: &mut Context<'_>,
        disks: &Disks<'_>,
        created: &BTreeSet<Name>,
        layout: &Layout,
        live: &Live,
    ) -> Result<()> {
        let mac = context.mac.as_ref().map(|mac| {
            let id = self.record.topology().hosts()[mac.host().name()];
            (mac.host(), &self.record.builds()[&id].derivation)
        });
        let table = self.section().table(layout);
        create::realise(
            disks,
            mac,
            &self.guests,
            created,
            context.daemon,
            live,
            table,
        )
        .await
    }

    /// Makes every absent machine this run can make exist, through `context`: switches this Mac
    /// while the log holds no `Status` of it or its host name names another host
    /// ([`create::switch`]), as a bar of `live` laid out for `layout`, its system setting the
    /// name, and checks again the credential of each guest of it the plan did not reach, which
    /// the switch makes reachable, and creates each guest of it whose disk is absent
    /// ([`create::guest`]); has each host whose credential differs write the declared one
    /// ([`Credentials::write`]), naming each that fails, which the next `deploy` checks again; then takes the log's folds, the plan's,
    /// or, when the log did not answer the plan, folded once it answers ([`create::folds`]).
    ///
    /// # Errors
    ///
    /// The Mac's switch or a guest's creation failing, the log failing to fold, and a log that
    /// did not answer the plan holding a `Declaration` once it answers.
    async fn create<'a>(
        self,
        context: Context<'a>,
        layout: &Layout,
        live: &Live,
    ) -> Result<Created<'a>> {
        let plan = self;
        let Context {
            declaration,
            reach,
            credentials,
            daemon,
            store,
            held,
            reused,
            mac,
            log,
            folds,
        } = context;
        let mut checked = plan.credentials.clone();
        if let Some(mac) = &mac {
            let id = plan.record.topology().hosts()[mac.host().name()];
            let reported = folds
                .as_ref()
                .is_some_and(|folds| folds.borrow().statuses().get(id).is_some());
            if !reported || plan.unnamed.is_some() {
                let derivation = &plan.record.builds()[&id].derivation;
                let table = plan.section().table(layout);
                create::switch(mac, derivation, daemon, live, table).await?;
                // The Mac's switch writes the files its guests are reached through and starts
                // them, so a guest the plan did not reach is checked again as it boots.
                let unreached: Vec<Name> = mac
                    .guests()
                    .map(|guest| guest.name().clone())
                    .filter(|guest| matches!(checked.get(guest), Some(Held::Unreached(_))))
                    .collect();
                checked.extend(credentials.check_booting(&unreached).await);
            }
            for guest in &plan.guests {
                let guest = declaration.host(guest)?;
                create::guest(mac, guest, daemon).await?;
            }
        }
        // A credential unchecked is the plan's line already; the next deploy checks it.
        let differs = checked.iter().filter(|(_, held)| **held == Held::Differs);
        for (host, _) in differs {
            match credentials.write(host).await {
                Ok(()) => eprintln!("wrote credential of host `{host}`"),
                Err(error) => {
                    eprintln!("failed to write credential of host `{host}`: {error:#}");
                    eprintln!("note: the next deploy retries");
                }
            }
        }
        let folds = match folds {
            Some(folds) => folds,
            None => {
                let folds = create::folds(&log, &plan.log, mac.as_ref()).await?;
                // The plan read no `Declaration`: a newest one now is what the plan has not
                // compared.
                if folds.borrow().declaration().is_some() {
                    return Err(Refusal::Unread.into());
                }
                folds
            }
        };
        Ok(Created {
            plan,
            declaration,
            reach,
            daemon,
            store,
            held,
            reused,
            log,
            folds,
        })
    }
}

/// What publishing acts through once every absent machine this run can make exists: the plan
/// answered, the locket and its log, the local nix daemon, the closures held in memory and the
/// builds of the newest `Declaration` the plan keeps, and the log's folds.
struct Created<'a> {
    plan: Plan,
    declaration: &'a declaration::Locket,
    reach: &'a Reach,
    daemon: &'a mut Daemon,
    store: Store,
    held: Vec<TempTag>,
    reused: Vec<Build>,
    log: Log,
    folds: Folds,
}

impl Created<'_> {
    /// Appends the plan's `Declaration`, serving its closures until an object host holds them or
    /// [`HOLD`] passes, then follows the locket until `interrupt` ends, if it does first,
    /// printing each host's line laid out for `layout` ([`report::follow`]). It waits for a store
    /// host to answer when the accounts section `restarted` one ([`reachable`]). Returns the section's
    /// exit code, of the hosts' records alone, with the count of how each host ended: success
    /// when every host runs its system, failure when one failed, [`UNFINISHED`] when the follow
    /// ended with hosts on their way, and [`INTERRUPTED`]. A darwin host other than this Mac whose
    /// process has yet to report is left, its line naming `locket deploy` on it.
    ///
    /// # Errors
    ///
    /// No object host reachable or a closure failing to add, with nothing appended; the append
    /// refused; and the log failing to answer the follow.
    async fn publish(
        self,
        layout: &Layout,
        live: &Live,
        interrupt: impl Future<Output = std::io::Result<()>>,
        restarted: &BTreeSet<Name>,
    ) -> Result<(ExitCode, Count)> {
        let Created {
            plan,
            declaration,
            reach,
            daemon,
            store,
            mut held,
            reused,
            log,
            folds,
        } = self;
        let table = plan.section().table(layout);
        let log_host = &plan.log;
        let record = &plan.record;
        let newest = plan.against.newest();
        let hosts = record.plan(newest.map(|newest| &newest.payload));
        let object_hosts = reachable(declaration, reach, restarted).await?;
        let local = plan.mac.as_ref();
        let (unreported, hosts): (Vec<_>, Vec<_>) =
            hosts.into_iter().partition(|(host, id, change, _)| {
                let declared = declaration.host(host);
                *change != Change::Removed
                    && Some(host) != local
                    && declared.is_ok_and(|host| host.class() == Class::Darwin)
                    && folds.borrow().statuses().get(*id).is_none()
            });
        for (host, ..) in &unreported {
            live.print(&table.line(&report::unreported(host)));
        }
        let waiting: Vec<_> = hosts
            .iter()
            .filter(|(_, id, change, system)| folds.borrow().awaits(*id, *change, system))
            .map(|(host, id, ..)| (host.clone(), *id, record.builder(*id)))
            .collect();
        let authors: BTreeSet<EndpointId> = waiting
            .iter()
            .flat_map(|(_, id, _)| record.heard(*id))
            .map(EndpointId::from)
            .collect();

        // The store hosts hold the closures of the builds the plan keeps; this store serves each
        // this machine holds too, for a store host new to the locket. A closure this machine does
        // not hold is not its to serve, so its failure to add is dropped.
        for build in &reused {
            if let Ok((_, tag)) = closure::add(&store, build.derivation.drv_path(), daemon).await {
                held.push(tag);
            }
        }
        let router = Router::builder(reach.endpoint().clone())
            .accept(object::ALPN, store.clone())
            .spawn();
        let closures = added(record, &reused);
        let planned = newest.map(|newest| newest.offset);
        let committed = log
            .writer()
            .commit(Batch::new().put_after(record, planned))
            .await;
        let appended = committed
            .map(|offsets| offsets.start)
            .map_err(|error| match error {
                log::Error::Conflict { .. } => anyhow!(Refusal::Superseded),
                error if error.is_timeout() => anyhow::Error::from(error).context(format!(
                    "timed out waiting for log host `{log_host}` to confirm the declaration"
                )),
                error => anyhow::Error::from(error),
            })?;
        tracing::info!(%appended, "appended declaration");

        // A delivery not seen is no failure: the hosts fetch from this process's store while the
        // follow runs, and their records decide the outcome.
        match hold(&store, &object_hosts, &closures).await {
            Ok(object_host) => {
                tracing::info!(%object_host, closures = closures.len(), "store host holds closures");
            }
            Err(error) => live.print(&format!("{error:#}")),
        }

        let insert = move |diagnostics: &mut Diagnostics, record: Record<Diagnostic>| {
            if authors.contains(&record.author) {
                diagnostics.insert(record.author, record);
            }
        };
        let diagnostics = log
            .after(appended)
            .fold(insert)
            .await
            .with_context(|| format!("failed to read the log of host `{log_host}`"))?;
        let mut report = Report::new(appended, waiting.into_iter());
        let followed = Followed { folds, diagnostics };
        let outcome = report::follow(&mut report, live, table, layout, followed, interrupt).await?;
        drop(held);
        // The outcome is the records'; a router that fails to stop changes none of them.
        router.shutdown().await.ok();
        let code = exit_code(outcome);
        // A Mac left for its own `deploy` is counted as pending.
        let left = unreported.iter().map(|_| Mark::Working);
        Ok((code, report.marks().chain(left).collect()))
    }
}

/// Returns the exit code of a follow that ended with `outcome`, or `None` after an interrupt.
fn exit_code(outcome: Option<Outcome>) -> ExitCode {
    match outcome {
        None => ExitCode::from(INTERRUPTED),
        Some(Outcome::Failed) => ExitCode::FAILURE,
        Some(Outcome::Converging) => ExitCode::from(UNFINISHED),
        Some(Outcome::Converged) => ExitCode::SUCCESS,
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

/// Returns the build of a host whose system evaluates to `derivation`, built by `builder`, kept
/// from `named`, the newest `Declaration`'s build of it, when that builds the same system: its
/// derivation and closure whole, as the store hosts hold them. `None` when there is no such build.
fn reuse(
    named: Option<&Build>,
    derivation: &Derivation<System>,
    builder: Option<Id<Host>>,
) -> Option<Build> {
    let named = named.filter(|named| named.system() == System::from(derivation))?;
    Some(Build {
        builder,
        ..named.clone()
    })
}

/// Returns the closures of `record` that this run added: each but those of `reused`, the builds
/// the plan keeps from the newest `Declaration`.
fn added(record: &Declaration, reused: &[Build]) -> BTreeSet<Closure> {
    let builds = record.builds().values();
    let kept = |closure: &Closure| reused.iter().any(|build| build.closure == *closure);
    builds
        .map(|build| build.closure)
        .filter(|closure| !kept(closure))
        .collect()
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
                .with_context(|| format!("failed to send systems to store host `{name}`"))?;
            Ok::<_, anyhow::Error>(name.clone())
        })
    });
    tokio::time::timeout(HOLD, select_ok(observed))
        .await
        .map_err(|_| {
            anyhow!(
                "timed out sending systems to a store host after {}",
                layout::duration(HOLD)
            )
        })
        .and_then(|held| held.map(|(name, _)| name))
}

/// How often a store host the accounts section restarted is asked again for an answer.
const RESTARTING: Duration = Duration::from_secs(2);

/// Returns each object host that answers on the object store's protocol within
/// [`log::ANSWER`], by name. When a store host is among `restarted`, its instance is down or
/// booting, and none answering is asked again every [`RESTARTING`] for as long as [`QUIET`],
/// saying so on standard error once.
async fn reachable(
    declaration: &declaration::Locket,
    reach: &Reach,
    restarted: &BTreeSet<Name>,
) -> Result<Vec<(Name, EndpointId)>> {
    let waits = declaration
        .topology()
        .roles()
        .store()
        .any(|name| restarted.contains(name));
    if !waits {
        return answering(declaration, reach).await;
    }
    until(
        QUIET,
        RESTARTING,
        || answering(declaration, reach),
        || eprintln!("waiting for a store host to answer: the accounts section restarted one"),
    )
    .await
}

/// Returns what `attempt` returns once it succeeds, asking again every `every` for as long as
/// `bound`; calls `waiting` once, at the first failure. A failure at the bound is returned.
async fn until<T, F: Future<Output = Result<T>>>(
    bound: Duration,
    every: Duration,
    mut attempt: impl FnMut() -> F,
    waiting: impl FnOnce(),
) -> Result<T> {
    let started = tokio::time::Instant::now();
    let mut waiting = Some(waiting);
    loop {
        let error = match attempt().await {
            Ok(answered) => return Ok(answered),
            Err(error) => error,
        };
        if started.elapsed() + every > bound {
            return Err(error.context(format!("no answer within {}", layout::duration(bound))));
        }
        if let Some(waiting) = waiting.take() {
            waiting();
        }
        tokio::time::sleep(every).await;
    }
}

/// Returns each object host that answers on the object store's protocol within
/// [`log::ANSWER`], by name, asking each once.
async fn answering(
    declaration: &declaration::Locket,
    reach: &Reach,
) -> Result<Vec<(Name, EndpointId)>> {
    let topology = declaration.topology();
    let attempts = topology.roles().store().map(|name| async move {
        let id = topology.hosts()[name].into();
        let host = format!("failed to connect to store host `{name}`");
        let connecting = reach.endpoint().connect(id, object::ALPN);
        let connected = match tokio::time::timeout(log::ANSWER, connecting).await {
            Ok(connected) => connected.with_context(|| host.clone()),
            Err(_) => Err(anyhow!(
                "timed out connecting to store host `{name}` after {}",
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
        return Err(unreached(&refusals));
    }
    Ok(reachable)
}

/// Returns why no object host is reachable: each object host's `refusals`, or, when there are
/// none, that `[roles]` names no object host.
fn unreached(refusals: &[String]) -> anyhow::Error {
    if refusals.is_empty() {
        anyhow!("missing host of role `store`")
    } else {
        anyhow!("no store host reachable: {}", refusals.join("; "))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use build::SecretRequirements;
    use expect_test::expect;
    use identity::UserName;
    use log::Offset;
    use nix::StorePath;
    use protocol::process::{RekeyedSecret, Secret, SecretName, Secrets};
    use protocol::{Deploy, Deploys, Status, Statuses};

    use super::*;

    // A follow's end decides the code: every host running is success, a failure is failure,
    // hosts still on their way are unfinished, and an interrupt is 128 and `SIGINT`.
    #[test]
    fn exit_code_is_the_records_outcome() {
        assert_eq!(exit_code(Some(Outcome::Converged)), ExitCode::SUCCESS);
        assert_eq!(exit_code(Some(Outcome::Failed)), ExitCode::FAILURE);
        assert_eq!(exit_code(Some(Outcome::Converging)), ExitCode::from(75));
        assert_eq!(exit_code(None), ExitCode::from(130));
    }

    // `diff`'s closing line names the lock it wrote, beside the locket's file, and is absent
    // when it wrote none.
    #[test]
    fn diff_names_the_lock_it_wrote() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("chain/dev.toml");
        let written = Written::new(dir.path(), &file);
        assert_eq!(written.wrote(), None);
        fs_err::create_dir(dir.path().join("chain")).expect("chain/");
        fs_err::write(dir.path().join("chain/dev.lock"), "{}").expect("a lock");
        assert_eq!(written.wrote().as_deref(), Some("wrote chain/dev.lock"));
    }

    // A declaration whose relay differs from what this machine's membership of the same locket
    // pins is refused; one whose log's id differs, as a membership written while the log's id was
    // its host's, is not; a machine of no locket, or of another, is not held.
    #[test]
    fn a_declaration_that_moves_the_relay_is_refused() {
        let membership = |name: &str, log: &str, relay: &str| -> Membership {
            format!("name = \"{name}\"\n[locket]\nid = \"{OLD}\"\nlog = \"{log}\"\n{relay}")
                .parse()
                .expect("a membership")
        };
        let relay = "relay = \"https://relay.example.org/\"";
        let installed = membership("dev", A, relay);
        assert!(held(None, &installed).is_ok());
        assert!(held(Some(&installed), &installed).is_ok());
        assert!(held(Some(&membership("prod", B, "")), &installed).is_ok());
        assert!(held(Some(&installed), &membership("dev", B, relay)).is_ok());
        let moved = held(Some(&installed), &membership("dev", A, "")).expect_err("the relay moved");
        assert!(
            matches!(moved, Refusal::Relay { declared: None, .. }),
            "{moved}"
        );
        expect!["relay n0's differs from `https://relay.example.org/`, which this machine's membership pins at `/etc/locket/membership.toml`; moving the relay is not built"].assert_eq(&moved.to_string());
    }

    // A store host's answer is asked for again every interval until the bound, which fails with
    // the last refusal; the wait is said once, and an answer at once says nothing.
    #[tokio::test(start_paused = true)]
    async fn an_answer_is_waited_for_within_its_bound() {
        let said = std::cell::Cell::new(0);
        let calls = std::cell::Cell::new(0);
        let every = Duration::from_secs(2);
        let answered = until(
            Duration::from_mins(1),
            every,
            || async {
                calls.set(calls.get() + 1);
                if calls.get() < 4 {
                    Err(anyhow!("refused"))
                } else {
                    Ok("answered")
                }
            },
            || said.set(said.get() + 1),
        )
        .await;
        assert_eq!(answered.expect("answered"), "answered");
        assert_eq!((calls.get(), said.get()), (4, 1));

        let started = tokio::time::Instant::now();
        let never: Result<()> = until(
            Duration::from_mins(1),
            every,
            || async { Err(anyhow!("refused")) },
            || {},
        )
        .await;
        expect!["no answer within 1m: refused"]
            .assert_eq(&format!("{:#}", never.expect_err("none")));
        assert!(started.elapsed() <= Duration::from_mins(1));

        let said = std::cell::Cell::new(0);
        until(
            Duration::from_mins(1),
            every,
            || async { Ok(()) },
            || said.set(1),
        )
        .await
        .expect("at once");
        assert_eq!(said.get(), 0);
    }

    // With no object host reachable, the error names each one's refusal, or, when `[roles]`
    // names none, says so.
    #[test]
    fn no_object_host_reachable_names_why() {
        let refusals = [String::from(
            "timed out connecting to store host `a` after 5s",
        )];
        expect![[r#"
            missing host of role `store`
            no store host reachable: timed out connecting to store host `a` after 5s
        "#]]
        .assert_eq(&format!("{}\n{}\n", unreached(&[]), unreached(&refusals)));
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

    // The closure `deploy` publishes for a host, installed into an empty store, is exactly the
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
            |_, _| {},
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

    pub(crate) const A: &str = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";
    pub(crate) const B: &str = "330e4b32bb0bed5b85fc62cf0ab5ef03b0d9c8b5ca02510d1913a248d0cca3fa";
    const OLD: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";
    const CLIENT: &str = "9f0d2e549fc723b164b3c05c01a596407725b4ba9090fed7e96c1650be296f93";
    const LAPTOP: &str = "f1ec1e0343d960f48ada399801608670f30e81f59d61778a814ede0f70e04bcc";

    /// The id of each host the tests name.
    const HOSTS: [(&str, &str); 5] = [
        ("a", A),
        ("b", B),
        ("old", OLD),
        ("client", CLIENT),
        ("laptop", LAPTOP),
    ];
    pub(crate) const PROCESS: &str =
        "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";

    pub(crate) fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    pub(crate) fn id(text: &str) -> Id<Host> {
        text.parse().expect("an id")
    }

    /// The system of `host` at `version`.
    pub(crate) fn system(host: &str, version: u8) -> System {
        let hash = format!("{version}").repeat(32);
        let path = format!("/nix/store/{hash}-nixos-system-{host}-26.11");
        nix::test_utils::system(path.parse::<StorePath>().expect("a store path"))
    }

    // A host whose system the newest `Declaration` names keeps that build whole, as the store
    // hosts hold it, though this machine evaluates another derivation of the same system; only
    // the closures this run adds are awaited.
    #[test]
    fn a_kept_build_is_the_declared_one_whole() {
        let newest = declaration(&[("a", 1), ("b", 1)]);
        let named = &newest.builds()[&id(A)];
        let here = nix::test_utils::derivation(
            "/nix/store/99999999999999999999999999999999-nixos-system-a-26.11.drv"
                .parse()
                .expect("a .drv"),
            system("a", 1).store_path().clone(),
        );
        let kept = reuse(Some(named), &here, Some(id(B))).expect("the same system");
        assert_eq!(kept.derivation, named.derivation);
        assert_eq!(kept.closure, named.closure);
        assert_eq!(kept.builder, Some(id(B)));
        let other = nix::test_utils::derivation(
            here.drv_path().clone(),
            system("a", 2).store_path().clone(),
        );
        assert_eq!(reuse(Some(named), &other, None), None);
        assert_eq!(reuse(None, &here, None), None);

        let next = declaration(&[("a", 1), ("b", 2)]);
        let added = added(&next, &[kept]);
        assert_eq!(added, BTreeSet::from([next.builds()[&id(B)].closure]));
    }

    /// A declaration naming each of `hosts` at its version, built by `a`.
    pub(crate) fn declaration(hosts: &[(&str, u8)]) -> Declaration {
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
            protocol::Roles::new(vec![name("a")], vec![name("a")]).expect("the roles"),
        )
        .expect("a topology");
        Declaration::new(topology, builds).expect("a declaration")
    }

    /// The plan of `declared` against `against`, in locket `dev` whose log `a` holds, with no
    /// Mac, guest or resource.
    fn plan(declared: &[(&str, u8)], against: Against) -> Plan {
        Plan {
            locket: name("dev"),
            log: name("a"),
            against,
            record: declaration(declared),
            mac: None,
            unnamed: None,
            guests: BTreeSet::new(),
            changes: BTreeMap::new(),
            reboots: BTreeSet::new(),
            credentials: BTreeMap::new(),
            requirements: BTreeMap::new(),
            unread: Vec::new(),
            unnamed_files: Vec::new(),
        }
    }

    /// Returns `text` without its ANSI styles.
    pub(crate) fn plain(text: &str) -> String {
        anstream::adapter::strip_str(text).to_string()
    }

    /// Returns `diff` as `diff` prints it to a pipe, without its styles: its lines.
    fn printed(plan: &Plan) -> Vec<String> {
        plain(&plan.section().render(&Layout::default()))
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The version and short hash of `host`'s system at `version`.
    fn shown(host: &str, version: u8) -> String {
        report::version(&name(host), &system(host, version))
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

    // A host that reboots is a note first, saying `deploy` asks for it unless given `--reboot`;
    // a user without a file of a name `locket.secrets` gives, and a secret file no host reads,
    // are each a note naming the file.
    #[test]
    fn secrets_missing_or_unread_are_notes() {
        let mut plan = plan(&[("a", 1)], Against::Nothing);
        assert_eq!(plan.notes().count(), 0);
        let secret = |name: &str| name.parse::<SecretName>().expect("a secret's name");
        let sealed = || RekeyedSecret {
            sealed: Seed::<Root>::generate()
                .child(&name("dev"))
                .child(&name("a"))
                .seal(&[b"", b""], b""),
            associated_data: [String::new(), String::new()],
        };
        let dyl: UserName = "dyl".parse().expect("a user");
        let opened = Secrets {
            services: BTreeMap::from([
                (secret("resend-key"), Secret::Sealed(sealed())),
                (secret("admin-password"), Secret::Derived),
                (secret("dkim"), Secret::Ed25519),
            ]),
            users: BTreeMap::from([(dyl, BTreeMap::from([(secret("git-token"), sealed())]))]),
        };
        let named = BTreeSet::from([secret("git-token"), secret("docker")]);
        plan.requirements = BTreeMap::from([(
            name("a"),
            Requirements {
                secrets: SecretRequirements { opened, named },
                accounts: declaration::Requirements::default(),
            },
        )]);
        plan.unread = vec![
            "modules/mail/stalwart/secrets/relay-key.secret"
                .parse()
                .expect("a secret"),
        ];
        plan.unnamed_files = vec![PathBuf::from("apps/spare.nix")];
        plan.reboots = BTreeSet::from([name("a")]);
        assert_eq!(
            plan.notes().collect::<Vec<_>>(),
            [
                "note: host `a` reboots into its new system, whose filesystems change; `deploy` \
                 asks first, with `--yes` too, unless given `--reboot`",
                "note: user `dyl` of host `a` has no secret `docker`, which `locket.secrets` \
                 names; seal `users/dyl/secrets/docker.secret`",
                "note: secret `modules/mail/stalwart/secrets/relay-key.secret` is read by no host of \
                 locket `dev`",
                "note: nothing names `apps/spare.nix`",
            ]
        );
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
                    String::from("locket 0.63.0 → 0.64.0"),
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
                    "  ~ b  locket 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3 · module \
                     modules/zsh changed · 4 files added (22222222)"
                ),
            ]
        );
        let at_80 = plain(&changed.section().render(&terminal(80)));
        assert_eq!(
            at_80.lines().skip(2).collect::<Vec<_>>(),
            [
                "  ~ b  locket 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3",
                "       module modules/zsh changed · 4 files added (22222222)",
            ]
        );
    }

    // A first run on a Mac whose host name names no host: the log, in a guest yet to exist, does
    // not answer, so the plan is against nothing and every host is new; the guest `a` is one this
    // Mac creates; and the Mac's line is new, its host name set to `laptop`.
    #[test]
    fn first_run_plans_against_nothing_and_names_the_mac_as_its_host() {
        let first = Plan {
            mac: Some(name("laptop")),
            unnamed: Some(String::from("studio.local")),
            guests: BTreeSet::from([name("a")]),
            ..plan(&[("a", 1), ("laptop", 1)], Against::Nothing)
        };
        assert_eq!(
            printed(&first),
            [
                String::from(
                    "machines  dev · log host `a` did not answer within 30s · every host is new"
                ),
                String::from("  + a       new guest (11111111)"),
                String::from("  + laptop  new (11111111)"),
                String::from("            host name studio.local → laptop"),
            ]
        );
    }

    // A Mac its host name names keeps its name; its line reads against the newest declaration,
    // as every host's.
    #[test]
    fn named_mac_keeps_its_name() {
        let named = Plan {
            mac: Some(name("laptop")),
            ..plan(&[("a", 1), ("laptop", 1)], Against::Newest(None))
        };
        assert_eq!(
            printed(&named)[1..3],
            [
                String::from("  + a       new (11111111)"),
                String::from("  + laptop  new (11111111)"),
            ]
        );
    }

    // On any machine, the plan lists a darwin host beside the NixOS hosts, against the newest
    // declaration, and its totals count it: unchanged while its system is the one the log names,
    // and changing otherwise.
    #[test]
    fn darwin_host_is_listed_and_counted_on_any_machine() {
        let newest = record(1, PROCESS, declaration(&[("a", 1), ("laptop", 1)]));
        let against = || Against::Newest(Some(newest.clone()));
        let unchanged = plan(&[("a", 1), ("laptop", 1)], against());
        assert_eq!(unchanged.mac, None);
        assert_eq!(
            printed(&unchanged)[1..],
            [
                format!("  = a       {}", shown("a", 1)),
                format!("  = laptop  {}", shown("laptop", 1)),
            ]
        );
        assert_eq!(unchanged.section().count().of(Mark::Unchanged), 2);

        let changed = plan(&[("a", 1), ("laptop", 2)], against());
        assert_eq!(
            printed(&changed)[2],
            format!("  ~ laptop  {}", shown("laptop", 2))
        );
        let count = changed.section().count();
        assert_eq!((count.of(Mark::Unchanged), count.of(Mark::Change)), (1, 1));
    }

    pub(crate) fn record<T>(offset: u64, author: &str, payload: T) -> Record<T> {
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
    pub(crate) fn deploy(
        offset: u64,
        host: &str,
        declared: u64,
        result: Result<u8, &str>,
    ) -> Record<Deploy> {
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

    pub(crate) fn status(
        offset: u64,
        host: &str,
        version: u8,
        result: Result<(), &str>,
    ) -> Record<Status> {
        let status = Status::new(
            system(if host == A { "a" } else { "b" }, version),
            result.map_err(str::to_owned),
        );
        record(offset, host, status)
    }

    /// Returns a plan and a deploy as `deploy` prints them for `layout`, without styles: the
    /// machines, `a` unchanged and `b` changed in its inputs and a guest's memory, against the
    /// deploy of 09:00; the accounts of
    /// [`accounts::tests::esther`]; then each change's outcome, one failing, `b` switching from
    /// the system it ran at 09:00 and running, and the summary.
    fn applied(layout: Layout) -> String {
        use accounts::tests::{bot, setting, verification};
        let newest = record(9, PROCESS, declaration(&[("a", 1), ("b", 1)]));
        let changes = [
            "locket 0.63.0 → 0.64.0",
            "nixpkgs e713fda → 0c1d2e3",
            "dev memory 12 → 14 GiB",
        ];
        let machines = Plan {
            changes: BTreeMap::from([(name("b"), changes.map(String::from).to_vec())]),
            ..plan(&[("a", 1), ("b", 2)], Against::Newest(Some(newest)))
        };
        let accounts = accounts::tests::esther();
        let section = machines.section();
        let resources = (accounts.render(&layout), accounts.count());
        let mut printed = report::plans(Some(Some(&section)), Some(resources), &layout) + "\n";
        let table = accounts.table(&layout);
        let made = |word, detail: &str| provision::Outcome::Made(word, detail.to_owned());
        let limited = provision::Outcome::Failed(provision::Failure::Limited {
            after: None,
            message: String::from(
                "429: 971: Please wait and consider throttling your request speed",
            ),
        });
        let outcomes = [
            (verification(), made("created", "proxied: false, ttl: 3600")),
            (setting("always_use_https"), made("updated", "value: on")),
            (setting("min_tls_version"), limited),
            (setting("ssl"), made("updated", "value: strict")),
            (
                bot(),
                made(
                    "updated",
                    "ai_training: disallow, ai_user: only_on_ad_pages",
                ),
            ),
        ];
        let mut changes = Vec::new();
        for (address, outcome) in outcomes {
            let line = accounts::outcome(&address, outcome);
            changes.push(line.mark);
            printed += &(table.line(&line) + "\n");
        }
        let hosts = machines.section().table(&layout);
        let declared = record(10, PROCESS, declaration(&[("a", 1), ("b", 2)]));
        let mut deploys = Deploys::default();
        deploys.insert(deploy(11, B, 10, Ok(2)));
        let mut statuses = Statuses::default();
        for running in [status(3, B, 1, Ok(())), status(12, B, 2, Ok(()))] {
            statuses.insert(running);
            let folds = Folds::of(Some(declared.clone()), deploys.clone(), statuses.clone());
            let line = report::line(&name("b"), id(B), &folds.borrow(), &layout);
            printed += &(hosts.line(&line) + "\n");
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

    /// A terminal `width` columns wide, twelve minutes after the deploy of 09:00.
    fn terminal(width: usize) -> Layout {
        let now = "2026-11-18T09:12:00Z".parse().expect("a time");
        Layout(Some(layout::Terminal { width, now }))
    }

    // On an 80-column terminal the TXT record's long content is cut at the width, a change prints
    // a field per line under the detail column, a single field's change without its name, and
    // the failure wraps its reason; on a 120-column terminal the content, the reason and the
    // changes fit on their lines.
    #[test]
    fn a_run_on_a_terminal_fits_its_width() {
        let both = [80, 120]
            .into_iter()
            .map(|width| format!("{width} columns\n{}", applied(terminal(width))))
            .collect::<String>();
        expect![[r#"
            80 columns
            machines  dev · 12 minutes ago
              = a  26.11 (11111111)
              ~ b  locket 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3
                   dev memory 12 → 14 GiB (22222222)

            cloudflare · esther-research.org
              + dns record TXT esther-research.org  content "google-site-verification=NhmJ3…
                                                    proxied false · ttl 3600
              ~ bot management                      ai_training  disabled → disallow
                                                    ai_user      disabled → only_on_ad_pages
              ~ setting always_use_https            off → on
              ~ setting min_tls_version             1.0 → 1.2
              ~ setting ssl                         full → strict

              1 host changes · 1 host unchanged · 1 resource new · 4 resources change
              2 resources unchanged

              ✓ dns record TXT esther-research.org
              ✓ setting always_use_https
              ✗ setting min_tls_version             rate limited: 429: 971: Please wait and
                                                    consider throttling your request speed
              ✓ setting ssl
              ✓ bot management
              … b  switching
                   26.11 (11111111) since 12 minutes ago
              ✓ b  26.11 (22222222) since 12 minutes ago
            ✗ 1 change failed · 1 host running · 4 changes
            120 columns
            machines  dev · 12 minutes ago
              = a  26.11 (11111111)
              ~ b  locket 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3 · dev memory 12 → 14 GiB (22222222)

            cloudflare · esther-research.org
              + dns record TXT esther-research.org  content "google-site-verification=NhmJ3sOM0Ewtlb2F9DEd5v85qArUdsqt7BOJXXBYGGI"
                                                    proxied false · ttl 3600
              ~ bot management                      ai_training  disabled → disallow
                                                    ai_user      disabled → only_on_ad_pages
              ~ setting always_use_https            off → on
              ~ setting min_tls_version             1.0 → 1.2
              ~ setting ssl                         full → strict

              1 host changes · 1 host unchanged · 1 resource new · 4 resources change · 2 resources unchanged

              ✓ dns record TXT esther-research.org
              ✓ setting always_use_https
              ✗ setting min_tls_version             rate limited: 429: 971: Please wait and consider throttling your request speed
              ✓ setting ssl
              ✓ bot management
              … b  switching
                   26.11 (11111111) since 12 minutes ago
              ✓ b  26.11 (22222222) since 12 minutes ago
            ✗ 1 change failed · 1 host running · 4 changes
        "#]].assert_eq(&both);
    }

    // To a pipe every value prints in full and the time in RFC 3339.
    #[test]
    fn a_run_to_a_pipe_prints_every_value() {
        assert_eq!(
            applied(Layout::default()),
            joined(&[
                "machines  dev · 2026-11-18T09:00:00Z",
                "  = a  26.11 (11111111)",
                "  ~ b  locket 0.63.0 → 0.64.0 · nixpkgs e713fda → 0c1d2e3 · dev memory 12 → 14 GiB (22222222)",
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
                "       26.11 (11111111) since 2026-11-18T09:00:00Z",
                "  ✓ b  26.11 (22222222) since 2026-11-18T09:00:00Z",
                "✗ 1 change failed · 1 host running · 4 changes",
            ])
        );
    }

    // A plan of no host and no service counts no changes.
    #[test]
    fn an_empty_plan_says_no_changes() {
        let machines = plan(&[], Against::Newest(None));
        let accounts = accounts::tests::empty();
        let layout = terminal(80);
        let resources = (accounts.render(&layout), accounts.count());
        assert_eq!(
            plain(&report::plans(
                Some(Some(&machines.section())),
                Some(resources),
                &layout
            )),
            "machines  dev\n\n  no changes\n"
        );
    }

    // A chain that holds no locket has an empty machines section: `diff` and `deploy` plan the
    // accounts alone and succeed; a provider they cannot read fails the run.
    #[tokio::test]
    async fn an_empty_chain_is_an_empty_machines_section() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        fs_err::create_dir_all(infrastructure.path().join("chain")).expect("chain/");
        fs_err::create_dir_all(infrastructure.path().join("accounts")).expect("accounts/");
        let key = infrastructure.path().join("key");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs_err::write(&key, hex).expect("the known-answer key");
        let root = Seed::<Root>::read(&key).expect("the key");
        let top = infrastructure.path();
        for verb in [
            Verb::Diff,
            Verb::Deploy {
                ask: true,
                reboot: false,
            },
        ] {
            let code = run(top, None, &root, verb).await;
            assert_eq!(code, ExitCode::SUCCESS, "{verb:?}");
        }
        let cloudflare = infrastructure.path().join("accounts/cloudflare");
        fs_err::create_dir_all(&cloudflare).expect("the provider");
        fs_err::write(cloudflare.join("012.dev.toml"), "").expect("an account");
        let deploy = Verb::Deploy {
            ask: true,
            reboot: false,
        };
        let code = run(top, None, &root, deploy).await;
        assert_eq!(code, ExitCode::FAILURE);
    }

    // `deploy` asks when something changes, unless told not to; when a host reboots it asks
    // unless told to reboot, `--yes` or not; `diff` never asks.
    #[test]
    fn a_reboot_is_asked_for_unless_told() {
        let deploy = |ask, reboot| Verb::Deploy { ask, reboot };
        assert!(deploy(true, false).asks(true, false));
        assert!(!deploy(true, false).asks(false, false));
        assert!(!deploy(false, false).asks(true, false));
        assert!(deploy(false, false).asks(true, true));
        assert!(deploy(true, false).asks(true, true));
        assert!(!deploy(false, true).asks(true, true));
        assert!(deploy(true, true).asks(true, true));
        assert!(!Verb::Diff.asks(true, true));
    }

    /// A publisher whose build here fails, and which publishes nothing.
    #[derive(Debug)]
    struct Unbuilt;

    impl Publisher for Unbuilt {
        async fn realise(&mut self, _: &Plan, _: &BTreeSet<Name>) -> Result<()> {
            Err(anyhow!("failed to build the system of host `m`"))
        }

        async fn publish(self, _: Plan, _: &BTreeSet<Name>) -> Result<(ExitCode, Count)> {
            panic!("a run whose build here failed publishes nothing")
        }
    }

    // A `deploy` whose plans change something asks first, and where standard input is no
    // terminal it cannot, so it is refused as a usage error with nothing changed; told not to
    // ask, it makes the changes. On a terminal the question would wait for its answer, so the
    // test runs where standard input is none, as in the build sandbox.
    #[tokio::test]
    async fn a_deploy_without_a_terminal_to_ask_is_refused() {
        if std::io::stdin().is_terminal() {
            return;
        }
        let layout = Layout::default();
        let live = Live::new(&layout);
        for (ask, code, failed) in [
            (true, ExitCode::from(USAGE), BTreeSet::new()),
            (false, ExitCode::FAILURE, BTreeSet::from(["accounts"])),
        ] {
            let accounts = Ok(accounts::tests::unopened());
            let deploy = Verb::Deploy { ask, reboot: false };
            let sections = sections::<Unbuilt>(Ok(None), accounts, &None, deploy, layout, &live);
            let (exited, summary) = sections.await;
            assert_eq!((exited, summary.failed), (code, failed), "asked: {ask}");
        }
    }

    // A `deploy` whose own build fails changes nothing: the accounts section, whose plan holds
    // changes, does not run, and the machines are not published.
    #[tokio::test]
    async fn a_build_here_that_fails_changes_nothing() {
        let layout = Layout::default();
        let live = Live::new(&layout);
        let accounts = accounts::tests::unopened();
        assert_eq!(accounts.count().of(Mark::New), 1, "the accounts' plan");
        let machines = Ok(Some((plan(&[("a", 1)], Against::Newest(None)), Unbuilt)));
        let deploy = Verb::Deploy {
            ask: false,
            reboot: false,
        };
        let (code, summary) = sections(machines, Ok(accounts), &None, deploy, layout, &live).await;
        assert_eq!(code, ExitCode::FAILURE);
        assert_eq!(summary.failed, BTreeSet::from(["machines"]));
        assert_eq!(summary.changes, Count::default());
    }

    // A host this run creates, a guest of this Mac or a cloud host whose instance the accounts
    // section creates, holds the declared credential from its image and is not checked; every
    // other host is.
    #[test]
    fn created_hosts_are_not_credential_checked() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("locket.toml");
        let text = r#"
            [locket]
            name = "dev"
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
            [roles]
            store = ["a"]
            [hosts.a]
            system = "x86_64-linux"
            [hosts.b]
            system = "x86_64-linux"
        "#;
        fs_err::write(&file, text).expect("the locket's file");
        let root = Seed::<Root>::generate();
        let locket = declaration::Locket::open(&file, &root).expect("the declaration");
        assert_eq!(checked(&locket, &BTreeSet::from([name("b")])), [name("a")]);
        assert_eq!(checked(&locket, &BTreeSet::new()), [name("a"), name("b")]);
    }
}
