//! `locket diff`, `locket deploy` and `locket status`: the deploy pipeline, and what it prints.
//!
//! [`run`] runs `diff` or `deploy` ([`Verb`]): two independent sections, the machines and the
//! accounts, each planned and printed; `deploy` then asks once whether to make the changes,
//! unless told not to ask, and publishes each. A failure of one section is reported and the
//! other runs on, and the exit status says whether either failed. [`status::run`] prints the
//! hosts' table from the log. [`reach`] is how every verb reaches the locket, and [`render`]
//! what they print.
//!
//! The accounts section ([`Accounts`]) needs the root seed and `accounts/` alone: it plans what
//! each account holds against its declaration and makes the changes, before the machines' are
//! published.
//!
//! A run is these steps, each a type made only from the one before.
//!
//! - [`observe`] → [`Observed`] and [`Accounts`]: what was read, by I/O alone; nothing changed.
//!   It evaluates the system of every host, of either class, to its derivation while the log
//!   folds; plans the accounts with what the hosts require while it adds the closure of each
//!   derivation the newest `Declaration` does not name to a store in memory; then checks the
//!   hosts' credentials ([`checked`]) but those of the hosts this run creates.
//! - [`Plan::new`] → [`Plan`]: what was decided, from what was read against the log's folds, or
//!   a [`Refusal`]. The plan prints one line per host against the newest `Declaration` the log
//!   holds ([`report::planned`]), the Mac's with its host name where it names another host.
//!   `diff` ends there.
//! - [`Run::run`]: prints both plans, asks, and acts in one order. What this machine builds of
//!   the plan is built before either section changes anything ([`Machines::realise`]): this
//!   Mac's system, and the image of each guest it creates and of each cloud host whose instance
//!   the accounts section creates. A failure stops the run with nothing changed. A system a
//!   builder host builds is built after the `Declaration` is appended; the plan has evaluated it
//!   and refused a builder that runs no system with the role, and its build's failure is a
//!   record. Then the accounts are published, then the machines.
//! - [`Machines::publish`]: every absent machine this run can make exists
//!   ([`Machines::create`]): this Mac switched while the log holds no `Status` of it or its host
//!   name names another host, its system setting the name, and each absent guest of it written;
//!   the log's folds are the plan's or, when the log did not answer the plan, as on a first run
//!   whose log lives in a guest yet to exist, folded once it answers. It serves the closures and
//!   appends a `Declaration` conditional on the one the plan read; an error before the append
//!   leaves the log as it was. Then it waits until a store host holds every closure the record
//!   names, and follows the locket ([`report::follow`]) until every host it waits for runs its
//!   system or has failed, or until nothing has been heard for [`QUIET`]. It waits for each host
//!   the plan names changed or new, and each unchanged host that runs another system than its
//!   own as the plan is read. A Mac other than this one whose process has yet to report is left,
//!   its line naming `locket deploy` on it.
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
use backon::{ConstantBuilder, Retryable as _};
use declaration::{Class, MEMBERSHIP, Membership, Secret};
use futures_util::future::{join_all, select_ok, try_join_all};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use identity::{EndpointId, Host, Id, Name, RelayUrl, Root, Seed};
use iroh::Endpoint;
use iroh::protocol::Router;
use iroh_blobs::api::TempTag;
use log::{Batch, Log, Record};
use nix::{Daemon, Derivation, StorePath, System};
use object::Store;
use protocol::fold::Ref;
use protocol::{Build, Change, Closure, Declaration, Diagnostic, Folds, Outcome};

use build::{Evaluate, Requirements, SystemConfiguration};

use crate::create::Disks;
use crate::credentials::{Credentials, Held};
use crate::mac::Mac;
use crate::reach::{Reach, warn_skipped};
use crate::render::{Count, Heading, Layout, Line, Live, Mark, Section, Summary, Table};
use crate::report::{Against, Diagnostics, Followed, Report};

mod accounts;
pub mod create;
mod credentials;
pub mod job;
#[cfg(test)]
mod locket;
mod mac;
pub mod reach;
pub mod render;
mod report;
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
/// `declared` names, its name and file, or none: observes and plans both sections, then prints
/// them and under [`Verb::Deploy`] publishes each ([`Run`]). A chain that holds no locket has an
/// empty machines section. Returns the run's exit code: a failure unless both sections succeed.
pub async fn run(
    infrastructure: &Path,
    declared: Option<(Name, PathBuf)>,
    root: &Seed<Root>,
    verb: Verb,
) -> ExitCode {
    let live = Live::new(&Layout::stdout());
    let written = (declared.as_ref()).map(|(_, file)| Written::new(infrastructure, file));
    let written = written.as_ref();
    let unobserved = async |machines| {
        let accounts = Accounts::plan(infrastructure, root, None, None, &live).await;
        let run = Run { machines, accounts };
        run.run(verb, written, &live).await.0
    };
    let (declaration, reach, mut daemon) = match open(declared.as_ref(), root).await {
        Ok(Some(opened)) => opened,
        unopened => return unobserved(unopened.map(|_| None)).await,
    };
    reach
        .close_after(async {
            let flake = build::Flake::new(&mut daemon, &declaration, infrastructure).await;
            let flake = flake.context("failed to lock the locket's flake and add it to the store");
            let flake = match flake {
                Ok(flake) => flake,
                Err(error) => return unobserved(Err(error)).await,
            };
            let credentials = Credentials::new(&declaration, root, reach.endpoint().clone());
            let disks = Disks::new(&flake, root);
            let nodename = mac::nodename();
            let mac = Mac::find(&disks, &nodename);
            if mac.is_none() && cfg!(target_os = "macos") {
                eprintln!(
                    "this Mac matches no declared host (host name `{nodename}`); the Mac is left \
                     as it is"
                );
            }
            let opened = Opened {
                declaration: &declaration,
                infrastructure,
                root,
                reach: &reach,
                credentials: &credentials,
                daemon: &mut daemon,
                mac,
                disks: Some(&disks),
            };
            let run = observe(opened, &flake, &live).await;
            run.run(verb, written, &live).await.0
        })
        .await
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
    /// Returns what the refusal's reader can do, which [`render::failed`] prints after it.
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
            render::failed(&format!("{section}: "), error);
            failed.insert(section);
        })
        .ok()
}

/// The plans of both sections, which a run prints and under [`Verb::Deploy`] publishes in one
/// order: what this machine builds of the machines, then the accounts, then the machines.
struct Run<'a> {
    /// The machines' plan with what acting on it takes; `None` when no locket is declared.
    machines: Result<Option<(Plan, Machines<'a>)>>,
    accounts: Result<Accounts<'a>>,
}

impl Run<'_> {
    /// Prints both plans, a blank line between them; a section's failure is reported and the
    /// other runs on. Under [`Verb::Diff`], names the lock `written` when the run changed it.
    /// Under [`Verb::Deploy`], asks where [`Verb::asks`] says; builds what this machine builds of
    /// the machines, with the cloud hosts the accounts section creates, and stops with nothing
    /// changed when that fails; then publishes the accounts, then the machines. Returns the
    /// run's exit code with the [`Summary`] it prints ([`summarise`]).
    async fn run(self, verb: Verb, written: Option<&Written>, live: &Live) -> (ExitCode, Summary) {
        let layout = live.layout();
        let mut failed = BTreeSet::new();
        let machines = reported("machines", self.machines, &mut failed);
        let accounts = reported("accounts", self.accounts, &mut failed);
        let sections = (machines.as_ref())
            .map(|machines| machines.as_ref().map(|(plan, _)| plan.section(layout)));
        let resources = (accounts.as_ref()).map(|accounts| (accounts.section(), accounts.count()));
        let changes = (sections.iter().flatten().chain(&resources)).any(|(_, count)| {
            [Mark::New, Mark::Change, Mark::Remove]
                .into_iter()
                .any(|mark| count.of(mark) > 0)
        });
        let sections = sections.as_ref().map(Option::as_ref);
        print!("{}", render::plans(sections, resources.as_ref(), layout));
        for note in machines.iter().flatten().flat_map(|(plan, _)| plan.notes()) {
            eprintln!("{note}");
        }
        if accounts.as_ref().is_some_and(Accounts::failed) {
            failed.insert("accounts");
        }
        let mut machines = machines.flatten();
        if verb == Verb::Diff {
            if let Some(line) = written.and_then(Written::wrote) {
                eprintln!("{line}");
            }
            return summarise(failed, Count::default(), None);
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
                    render::failed("", &error);
                    return (ExitCode::from(USAGE), Summary::default());
                }
            }
        }
        println!();
        let created = accounts.as_ref().map(Accounts::created);
        let realised = match &mut machines {
            Some((plan, machines)) => {
                let created = created.unwrap_or_default();
                machines.realise(plan, &created, live).await
            }
            None => Ok(()),
        };
        let (mut changes, mut hosts) = (Count::default(), None);
        if reported("machines", realised, &mut failed).is_some() {
            let restarted = accounts.as_ref().map(Accounts::restarted);
            if let Some(accounts) = accounts {
                let published = accounts.publish(live).await;
                changes = reported("accounts", published, &mut failed).unwrap_or_default();
            }
            if let Some((plan, machines)) = machines {
                let restarted = restarted.unwrap_or_default();
                let interrupt = tokio::signal::ctrl_c();
                let published = machines.publish(plan, &restarted, live, interrupt).await;
                hosts = reported("machines", published, &mut failed);
            }
        }
        let (code, summary) = summarise(failed, changes, hosts);
        println!("{summary}");
        (code, summary)
    }
}

/// Returns a run's exit code and summary from `failed`, the sections that failed; `changes`, how
/// each change to the accounts ended; and `hosts`, the machines' exit code and how each host
/// ended, once published. The code is the machines' when it is a failure, as an interrupt's;
/// else a failure when a section failed.
fn summarise(
    failed: BTreeSet<&'static str>,
    changes: Count,
    hosts: Option<(ExitCode, Count)>,
) -> (ExitCode, Summary) {
    let (code, hosts) = hosts.unzip();
    let code = match code {
        Some(code) if code != ExitCode::SUCCESS => code,
        _ if !failed.is_empty() => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    };
    let hosts = hosts.unwrap_or_default();
    let summary = Summary {
        failed,
        hosts,
        changes,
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

    /// Returns the machines section of the plan with its count: the locket, and when the deploy
    /// the plan is read against was made, or why every host is new; then each host's line
    /// ([`report::planned`]), this Mac's with its host name and the host's where they differ.
    fn section(&self, layout: &Layout) -> (Section, Count) {
        let newest = self.against.newest().map(|newest| &newest.payload);
        let lines: Vec<Line> = (self.record.plan(newest).into_iter())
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
        let count = lines.iter().map(|line| line.mark).collect();
        let against = match &self.against {
            Against::Nothing => format!(
                " · log host `{}` did not answer within {} · every host is new",
                self.log,
                render::duration(log::ANSWER)
            ),
            Against::Newest(None) => String::new(),
            Against::Newest(Some(newest)) => format!(" · {}", layout.time(newest.time)),
        };
        let heading = format!("{}  {}{against}", Heading("machines"), self.locket);
        (Section(vec![(heading, lines)]), count)
    }

    /// Returns the table of the machines section's lines.
    fn table(&self, layout: &Layout) -> Table {
        self.section(layout).0.table(layout)
    }
}

/// What observing an opened locket reads through: the locket, its directory and key, its reach,
/// its hosts' credentials, the local nix daemon, this Mac as its darwin host, and the disks this
/// machine writes images with, absent where it builds none.
struct Opened<'a> {
    declaration: &'a declaration::Locket,
    infrastructure: &'a Path,
    root: &'a Seed<Root>,
    reach: &'a Reach,
    credentials: &'a Credentials<'a>,
    daemon: &'a mut Daemon,
    mac: Option<Mac<'a>>,
    disks: Option<&'a Disks<'a>>,
}

/// Observes `opened` and plans both sections, changing nothing. Evaluates every host and the
/// locket's own modules through `evaluate` while the log folds ([`evaluated`]); then plans the
/// accounts with what the hosts require while it adds the closure of each host whose system the
/// newest `Declaration` does not build to a store in memory ([`add`]) and reads the
/// configurations of each host whose system changes; then checks the credential of each host
/// [`checked`] gives, but the guests of this Mac whose disk is absent and the cloud hosts the
/// accounts section creates ([`Credentials::check`]); and decides the machines' plan
/// ([`Plan::new`]).
async fn observe<'a>(opened: Opened<'a>, evaluate: &impl Evaluate, live: &Live) -> Run<'a> {
    let Opened {
        declaration,
        infrastructure,
        root,
        reach,
        credentials,
        daemon,
        mac,
        disks,
    } = opened;
    let accounts = async |hosts| Accounts::plan(infrastructure, root, hosts, disks, live).await;
    let (log, _) = reach.log();
    let Evaluated {
        hosts,
        records,
        folds,
    } = match evaluated(declaration, evaluate, &log, live).await {
        Ok(evaluated) => evaluated,
        Err(error) => {
            let accounts = accounts(None).await;
            let machines = Err(error);
            return Run { machines, accounts };
        }
    };
    let requirements = (hosts.iter())
        .map(|(host, .., required)| (host.clone(), required.accounts.clone()))
        .collect();
    let required = accounts::Evaluated {
        locket: declaration,
        records: &records,
        requirements: &requirements,
    };
    let newest = (folds.as_ref())
        .and_then(|folds| (folds.borrow().declaration()).map(|newest| newest.payload.clone()));
    let mut provided = Provided::new(reach.endpoint());
    let adding = async {
        let hosts = add(hosts, newest.as_ref(), &mut provided, daemon).await?;
        let configurations = configurations(&hosts, newest.as_ref(), daemon).await;
        Ok::<_, anyhow::Error>((hosts, configurations))
    };
    let (accounts, added) = tokio::join!(accounts(Some(required)), adding);
    let guests: BTreeSet<Name> = (mac.iter())
        .flat_map(Mac::guests)
        .filter(|guest| !build::disk(guest.name()).exists())
        .map(|guest| guest.name().clone())
        .collect();
    let created = guests.iter().cloned();
    let created: BTreeSet<Name> =
        (created.chain(accounts.iter().flat_map(Accounts::created))).collect();
    let machines = async {
        let (hosts, configurations) = added?;
        let observed = Observed {
            hosts,
            configurations,
            credentials: credentials.check(&checked(declaration, &created)).await,
            mac: mac.as_ref().map(|mac| mac.host().name().clone()),
            unnamed: (mac.as_ref().filter(|mac| !mac.named())).map(|_| mac::nodename()),
            guests,
            unnamed_files: declaration.unnamed()?,
        };
        let plan = Plan::new(
            declaration,
            folds.as_ref().map(Folds::borrow).as_ref(),
            observed,
        )?;
        let machines = Machines {
            declaration,
            reach,
            credentials,
            daemon,
            provided,
            mac,
            disks,
            log,
            folds,
        };
        Ok(Some((plan, machines)))
    };
    let machines = machines.await;
    Run { machines, accounts }
}

/// The locket evaluated and the log folded: each host with its id, its builder, its system's
/// derivation and what it requires; the records the locket's modules state; and the log's
/// folds, `None` when the log did not answer.
struct Evaluated {
    hosts: Vec<(
        Name,
        Id<Host>,
        Option<Id<Host>>,
        Derivation<System>,
        Requirements,
    )>,
    records: declaration::dns::Records,
    folds: Option<Folds>,
}

/// Evaluates every host of `declaration`, at once, and the locket's own modules through
/// `evaluate`, each host a bar of `live`, while `log` folds.
///
/// # Errors
///
/// A host or the locket's modules failing to evaluate, the log failing to fold for another
/// reason than not answering, and the log refusing the fold of skipped declarations.
async fn evaluated(
    declaration: &declaration::Locket,
    evaluate: &impl Evaluate,
    log: &Log,
    live: &Live,
) -> Result<Evaluated> {
    let ids = declaration.topology().hosts();
    let log_host = declaration.topology().roles().log();
    let names: Vec<render::Name> = ids.keys().map(|host| host.as_str().into()).collect();
    let table = live.layout().table(&names);
    let hosts = stream::iter(ids)
        .map(|(host, &id)| async move {
            let _bar = live.bar(table, &host.as_str().into(), "evaluating");
            let declared = declaration.host(host)?;
            let (derivation, requirements) =
                tokio::join!(evaluate.system(declared), evaluate.requirements(declared));
            let derivation =
                derivation.with_context(|| format!("failed to evaluate host `{host}`"))?;
            let requirements = requirements
                .with_context(|| format!("failed to evaluate what host `{host}` requires"))?;
            let builder = build::builder(declaration, declared).map(|builder| ids[builder.name()]);
            Ok::<_, anyhow::Error>((host.clone(), id, builder, derivation, requirements))
        })
        .buffered(ids.len())
        .try_collect::<Vec<_>>();
    let records = async {
        let records = evaluate.records().await;
        records.context("failed to evaluate the locket's modules")
    };
    let folds = async {
        let folds = match Folds::fold(log).await {
            Ok(folds) => folds,
            // The plan is read against nothing; its first line says the log did not answer.
            Err(error) if error.is_timeout() => return Ok(None),
            Err(error) => {
                let error = anyhow::Error::from(error);
                return Err(error.context(format!("failed to read the log of host `{log_host}`")));
            }
        };
        warn_skipped(log, log_host).await?;
        Ok(Some(folds))
    };
    let (hosts, records, folds) = tokio::try_join!(hosts, records, folds)?;
    Ok(Evaluated {
        hosts,
        records,
        folds,
    })
}

/// Returns each of `hosts` with its build, kept from `newest`, the newest `Declaration`, where
/// that builds the same system ([`reuse`]), which the store hosts hold, and otherwise added to
/// `provided` in order through `daemon`.
///
/// # Errors
///
/// A closure failing to add.
async fn add(
    hosts: Vec<(
        Name,
        Id<Host>,
        Option<Id<Host>>,
        Derivation<System>,
        Requirements,
    )>,
    newest: Option<&Declaration>,
    provided: &mut Provided,
    daemon: &mut Daemon,
) -> Result<Vec<(Name, Id<Host>, Build, Requirements)>> {
    let mut built = Vec::new();
    for (host, id, builder, derivation, required) in hosts {
        let named = newest.and_then(|newest| newest.builds().get(&id));
        let build = match reuse(named, &derivation, builder) {
            Some(build) => build,
            None => {
                let closure = provided.add(derivation.drv_path(), daemon).await;
                let closure =
                    closure.with_context(|| format!("failed to add host `{host}` to the store"))?;
                Build {
                    derivation,
                    closure,
                    builder,
                }
            }
        };
        built.push((host, id, build, required));
    }
    Ok(built)
}

/// Returns the configurations of the system `newest` names and of the one declared, for each of
/// `hosts` whose system changes, where both read through `daemon`.
async fn configurations(
    hosts: &[(Name, Id<Host>, Build, Requirements)],
    newest: Option<&Declaration>,
    daemon: &mut Daemon,
) -> BTreeMap<Name, (SystemConfiguration, SystemConfiguration)> {
    let mut configurations = BTreeMap::new();
    for (host, id, build, _) in hosts {
        let named = newest.and_then(|newest| newest.builds().get(id));
        let Some(named) = named.filter(|named| named.system() != build.system()) else {
            continue;
        };
        // A change whose systems do not read is shown without what it changes.
        let held = SystemConfiguration::of_derivation(named.derivation.drv_path(), daemon).await;
        let declared = SystemConfiguration::of_derivation(build.derivation.drv_path(), daemon);
        if let (Ok(Some(held)), Ok(Some(declared))) = (held, declared.await) {
            configurations.insert(host.clone(), (held, declared));
        }
    }
    configurations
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

/// What the machines section reads before it decides, by I/O alone ([`observe`]).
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

/// What the machines section acts through once planned: the locket, its reach and its hosts'
/// credentials, the local nix daemon, the closures it provides, this Mac
/// as its darwin host, the disks it writes images with, and the log with its folds when the log
/// answered the plan.
struct Machines<'a> {
    declaration: &'a declaration::Locket,
    reach: &'a Reach,
    credentials: &'a Credentials<'a>,
    daemon: &'a mut Daemon,
    provided: Provided,
    mac: Option<Mac<'a>>,
    disks: Option<&'a Disks<'a>>,
    log: Log,
    folds: Option<Folds>,
}

impl Machines<'_> {
    /// Builds what this machine builds of `plan` before anything changes ([`create::realise`]):
    /// this Mac's system, and the images of the guests it creates and of `created`, the cloud
    /// hosts whose instance the accounts section creates. Without disks nothing is built.
    ///
    /// # Errors
    ///
    /// What [`create::realise`] returns.
    async fn realise(&mut self, plan: &Plan, created: &BTreeSet<Name>, live: &Live) -> Result<()> {
        let Some(disks) = self.disks else {
            return Ok(());
        };
        let mac = self.mac.as_ref().map(|mac| {
            let id = plan.record.topology().hosts()[mac.host().name()];
            (mac.host(), &plan.record.builds()[&id].derivation)
        });
        let table = plan.table(live.layout());
        let daemon = &mut *self.daemon;
        create::realise(disks, mac, &plan.guests, created, daemon, live, table).await
    }

    /// Makes every absent machine this run can make exist ([`Machines::create`]), then appends
    /// `plan`'s `Declaration`, serving its closures until a store host holds them or [`HOLD`]
    /// passes, and follows the locket until `interrupt` ends, if it does first, printing each
    /// host's line in `live` ([`report::follow`]). Waits for a store host to answer when the
    /// accounts section `restarted` one ([`reachable`]). Returns the section's exit code, of the
    /// hosts' records alone ([`exit_code`]), with how each host ended. A darwin host other than
    /// this Mac whose process has yet to report is left, its line naming `locket deploy` on it,
    /// and counted as pending.
    ///
    /// # Errors
    ///
    /// Those of [`Machines::create`]; no store host reachable or a closure failing to add, with
    /// nothing appended; the append refused; and the log failing to answer the follow.
    async fn publish(
        mut self,
        plan: Plan,
        restarted: &BTreeSet<Name>,
        live: &Live,
        interrupt: impl Future<Output = std::io::Result<()>>,
    ) -> Result<(ExitCode, Count)> {
        let folds = self.create(&plan, live).await?;
        let table = plan.table(live.layout());
        let record = &plan.record;
        let newest = plan.against.newest();
        let hosts = record.plan(newest.map(|newest| &newest.payload));
        let store_hosts = reachable(self.declaration, self.reach, restarted).await?;
        let (unreported, hosts): (Vec<_>, Vec<_>) =
            hosts.into_iter().partition(|(host, id, change, _)| {
                let declared = self.declaration.host(host);
                *change != Change::Removed
                    && Some(host) != plan.mac.as_ref()
                    && declared.is_ok_and(|host| host.class() == Class::Darwin)
                    && folds.borrow().statuses().get(*id).is_none()
            });
        for (host, ..) in &unreported {
            live.print(&table.line(&report::unreported(host)));
        }
        let waiting: Vec<_> = (hosts.iter())
            .filter(|(_, id, change, system)| folds.borrow().awaits(*id, *change, system))
            .map(|(host, id, ..)| (host.clone(), *id, record.builder(*id)))
            .collect();
        let authors: BTreeSet<EndpointId> = (waiting.iter())
            .flat_map(|(_, id, _)| record.heard(*id))
            .map(EndpointId::from)
            .collect();

        // The store hosts hold the closures of the builds the plan keeps; this store serves each
        // this machine holds too, for a store host new to the locket. A closure this machine does
        // not hold is not its to serve, so its failure to add is dropped.
        let kept = kept(record, newest.map(|newest| &newest.payload));
        for build in &kept {
            self.provided
                .add(build.derivation.drv_path(), self.daemon)
                .await
                .ok();
        }
        let router = self.provided.serve(self.reach.endpoint());
        let closures = added(record, &kept);
        let planned = newest.map(|newest| newest.offset);
        let committed = (self.log.writer())
            .commit(Batch::new().put_after(record, planned))
            .await;
        let appended = committed
            .map(|offsets| offsets.start)
            .map_err(|error| match error {
                log::Error::Conflict { .. } => anyhow!(Refusal::Superseded),
                error if error.is_timeout() => anyhow::Error::from(error).context(format!(
                    "timed out waiting for log host `{}` to confirm the declaration",
                    plan.log
                )),
                error => anyhow::Error::from(error),
            })?;
        tracing::info!(%appended, "appended declaration");

        // A delivery not seen is no failure: the hosts fetch from this process's store while the
        // follow runs, and their records decide the outcome.
        match hold(&self.provided.store, &store_hosts, &closures).await {
            Ok(store_host) => {
                tracing::info!(%store_host, closures = closures.len(), "store host holds closures");
            }
            Err(error) => live.print(&format!("{error:#}")),
        }

        let insert = move |diagnostics: &mut Diagnostics, record: Record<Diagnostic>| {
            if authors.contains(&record.author) {
                diagnostics.insert(record.author, record);
            }
        };
        let diagnostics = (self.log.after(appended).fold(insert).await)
            .with_context(|| format!("failed to read the log of host `{}`", plan.log))?;
        let mut report = Report::new(appended, waiting.into_iter());
        let followed = Followed { folds, diagnostics };
        let outcome = report::follow(&mut report, live, table, followed, interrupt).await?;
        drop(self.provided);
        // The outcome is the records'; a router that fails to stop changes none of them.
        router.shutdown().await.ok();
        let left = unreported.iter().map(|_| Mark::Working);
        Ok((exit_code(outcome), report.marks().chain(left).collect()))
    }

    /// Makes every absent machine `plan` names that this run can make: switches this Mac while
    /// the log holds no `Status` of it or its host name names another host ([`create::switch`]),
    /// its system setting the name, and checks again the credential of each guest of it the plan
    /// did not reach, which the switch makes reachable, and creates each guest of it whose disk is
    /// absent ([`create::guest`]); has each host whose credential differs write the declared one
    /// ([`Credentials::write`]), naming each that fails, which the next `deploy` checks again.
    /// Returns the log's folds: the plan's, or, when the log did not answer the plan, folded once
    /// it answers ([`create::folds`]).
    ///
    /// # Errors
    ///
    /// The Mac's switch or a guest's creation failing, the log failing to fold, and a log that
    /// did not answer the plan holding a `Declaration` once it answers ([`Refusal::Unread`]).
    async fn create(&mut self, plan: &Plan, live: &Live) -> Result<Folds> {
        let mut checked = plan.credentials.clone();
        if let Some(mac) = &self.mac {
            let id = plan.record.topology().hosts()[mac.host().name()];
            let reported = (self.folds.as_ref())
                .is_some_and(|folds| folds.borrow().statuses().get(id).is_some());
            if !reported || plan.unnamed.is_some() {
                let derivation = &plan.record.builds()[&id].derivation;
                let table = plan.table(live.layout());
                create::switch(mac, derivation, self.daemon, live, table).await?;
                // The Mac's switch writes the files its guests are reached through and starts
                // them, so a guest the plan did not reach is checked again as it boots.
                let unreached: Vec<Name> = (mac.guests())
                    .map(|guest| guest.name().clone())
                    .filter(|guest| matches!(checked.get(guest), Some(Held::Unreached(_))))
                    .collect();
                checked.extend(self.credentials.check_booting(&unreached).await);
            }
            for guest in &plan.guests {
                let guest = self.declaration.host(guest)?;
                create::guest(mac, guest, self.daemon).await?;
            }
        }
        // A credential unchecked is the plan's line already; the next deploy checks it.
        let differs = checked.iter().filter(|(_, held)| **held == Held::Differs);
        for (host, _) in differs {
            match self.credentials.write(host).await {
                Ok(()) => eprintln!("wrote credential of host `{host}`"),
                Err(error) => {
                    eprintln!("failed to write credential of host `{host}`: {error:#}");
                    eprintln!("note: the next deploy retries");
                }
            }
        }
        if let Some(folds) = &self.folds {
            return Ok(folds.clone());
        }
        let folds = create::folds(&self.log, &plan.log, self.mac.as_ref()).await?;
        // The plan read no `Declaration`: a newest one now is what the plan has not compared.
        if folds.borrow().declaration().is_some() {
            return Err(Refusal::Unread.into());
        }
        Ok(folds)
    }
}

/// Closures this process provides on its endpoint from a store in memory, each added from nix's
/// store and held until this is dropped, served once [`Provided::serve`] spawns the router.
pub(crate) struct Provided {
    store: Store,
    held: Vec<TempTag>,
}

impl Provided {
    /// Returns an empty store on `endpoint`.
    pub(crate) fn new(endpoint: &Endpoint) -> Provided {
        Provided {
            store: Store::memory(endpoint),
            held: Vec::new(),
        }
    }

    /// Adds the closure of `drv` from `daemon`'s store, and returns it.
    pub(crate) async fn add(&mut self, drv: &StorePath, daemon: &mut Daemon) -> Result<Closure> {
        let added = closure::add(&self.store, drv, daemon).await;
        let (closure, tag) =
            added.with_context(|| format!("failed to add `{drv}` to the store"))?;
        self.held.push(tag);
        Ok(closure)
    }

    /// Serves the store on `endpoint` until the router returned shuts down or drops.
    pub(crate) fn serve(&self, endpoint: &Endpoint) -> Router {
        Router::builder(endpoint.clone())
            .accept(object::ALPN, self.store.clone())
            .spawn()
    }
}

/// What a [`wait`] ended with.
pub(crate) enum Waited<T, I> {
    /// What it waited for.
    Came(T),
    /// The deadline passed first.
    Passed,
    /// The interrupt came first, with its output.
    Interrupted(I),
}

/// Waits for `until` until `deadline` passes, when one is given, or `interrupt` completes,
/// whichever is first.
pub(crate) async fn wait<T, I>(
    until: impl Future<Output = T>,
    deadline: Option<tokio::time::Instant>,
    interrupt: impl Future<Output = I>,
) -> Waited<T, I> {
    let passed = async {
        match deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        came = until => Waited::Came(came),
        () = passed => Waited::Passed,
        interrupted = interrupt => Waited::Interrupted(interrupted),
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

/// Returns the builds of `record` kept from `newest`, the newest `Declaration`: each whose
/// closure is the one `newest` builds for its host, which the store hosts hold.
fn kept(record: &Declaration, newest: Option<&Declaration>) -> Vec<Build> {
    let builds = record.builds().iter();
    let kept = builds.filter(|(id, build)| {
        let named = newest.and_then(|newest| newest.builds().get(id));
        named.is_some_and(|named| named.closure == build.closure)
    });
    kept.map(|(_, build)| build.clone()).collect()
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
                render::duration(HOLD)
            )
        })
        .and_then(|held| held.map(|(name, _)| name))
}

/// How a store host the accounts section restarted is asked again for an answer: every two
/// seconds for as long as [`QUIET`].
const RESTARTING: ConstantBuilder = ConstantBuilder::new()
    .with_delay(Duration::from_secs(2))
    .with_max_times(QUIET.as_secs() as usize / 2 - 1);

/// Returns each object host that answers on the object store's protocol within
/// [`log::ANSWER`], by name. When a store host is among `restarted`, its instance is down or
/// booting, and none answering is asked again as [`RESTARTING`] says, saying so on standard
/// error once.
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
    let mut said = false;
    let answered = (|| answering(declaration, reach))
        .retry(RESTARTING)
        .notify(|_, _| {
            if !std::mem::replace(&mut said, true) {
                eprintln!("waiting for a store host to answer: the accounts section restarted one");
            }
        })
        .await;
    answered.with_context(|| format!("no answer within {}", render::duration(QUIET)))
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
                render::duration(log::ANSWER)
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
        let endpoint = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await
            .expect("an endpoint");
        let mut provided = Provided::new(&endpoint);
        let closure = provided
            .add(derivation.drv_path(), &mut evaluated.daemon)
            .await;
        let closure = closure.expect("the closure");

        let mut installed = TestStore::new().await;
        closure::install(
            closure,
            Some(&provided.store),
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

    pub(crate) use crate::render::plain;

    /// Returns `diff` as `diff` prints it to a pipe, without its styles: its lines.
    fn printed(plan: &Plan) -> Vec<String> {
        let layout = Layout::default();
        plain(&plan.section(&layout).0.render(&layout))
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
        let at_80 = plain(&changed.section(&terminal(80)).0.render(&terminal(80)));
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
        assert_eq!(
            unchanged.section(&Layout::default()).1.of(Mark::Unchanged),
            2
        );

        let changed = plan(&[("a", 1), ("laptop", 2)], against());
        assert_eq!(
            printed(&changed)[2],
            format!("  ~ laptop  {}", shown("laptop", 2))
        );
        let count = changed.section(&Layout::default()).1;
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
        let section = machines.section(&layout);
        let resources = (accounts.section(), accounts.count());
        let mut printed = render::plans(Some(Some(&section)), Some(&resources), &layout) + "\n";
        let table = resources.0.table(&layout);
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
        let hosts = machines.table(&layout);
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
        Layout(Some(render::Terminal { width, now }))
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
        let resources = (accounts.section(), accounts.count());
        let machines = machines.section(&layout);
        assert_eq!(
            plain(&render::plans(
                Some(Some(&machines)),
                Some(&resources),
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
            let run = Run {
                machines: Ok(None),
                accounts: Ok(accounts::tests::unopened()),
            };
            let deploy = Verb::Deploy { ask, reboot: false };
            let (exited, summary) = run.run(deploy, None, &live).await;
            assert_eq!((exited, summary.failed), (code, failed), "asked: {ask}");
        }
    }

    // A run's exit code is the machines' when it is a failure, as an interrupt's, else a failure
    // when a section failed, as the machines' build here, which publishes nothing.
    #[test]
    fn a_run_exits_with_the_machines_failure_first() {
        let hosts = |code: u8| Some((ExitCode::from(code), Count::default()));
        let failed = |sections: &[&'static str]| sections.iter().copied().collect();
        for (sections, hosts, code) in [
            (failed(&["machines"]), None, ExitCode::FAILURE),
            (
                failed(&["accounts"]),
                hosts(INTERRUPTED),
                ExitCode::from(INTERRUPTED),
            ),
            (failed(&["accounts"]), hosts(0), ExitCode::FAILURE),
            (failed(&[]), hosts(UNFINISHED), ExitCode::from(UNFINISHED)),
            (failed(&[]), hosts(0), ExitCode::SUCCESS),
        ] {
            assert_eq!(summarise(sections, Count::default(), hosts).0, code);
        }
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
