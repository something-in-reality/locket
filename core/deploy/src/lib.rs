//! deploy: the operator's pipeline from a locket's files to switched hosts, which `locket diff`,
//! `locket deploy` and `locket status` run.
//!
//! [`Deploy`] holds what a run reads: the locket, the key, the evaluation of the locket's systems
//! ([`build::Evaluate`]), and the providers and drivers the operator's binary links
//! ([`Linked`]). [`Deploy::run`] runs its stages, one module each:
//!
//! | Stage | Does |
//! |---|---|
//! | [`evaluate`] | Evaluates each host's system and configuration, the topology, what the locket requires, and what `diff` notes of its files |
//! | [`observe`] | Folds the log and reads the configurations of the systems it names |
//! | [`machines`] | Plans each driver's machines against the requirements, fetches the images they boot, makes a change, and reads a changed machine's console |
//! | [`provide`] | Plans each provider against the requirements, and applies a plan |
//! | [`plan`] | Decides, purely, what the declaration changes against what was observed: [`Plan`] |
//! | [`publish`] | Adds each system's closure, appends the `Declaration` and its jobs, and serves the closures until a store host holds them |
//! | [`follow`] | Follows the hosts until each runs its system or fails, showing the console of a made machine that does not answer |
//!
//! [`Verb::Diff`] evaluates, observes, plans and prints the plan; [`Verb::Deploy`] asks once when
//! the plan changes something, naming the hosts it reboots and the machines it deletes, unless
//! consented to, then brings in this machine where it is a Mac that is a host and has not
//! reported ([`darwin`]), fetches the images the created and replaced machines boot, deletes
//! machines, applies each provider's plan, creates, updates and replaces machines, publishes and
//! follows.
//! Before anything changes a run refuses ([`Refusal`]) a requirement no provider satisfies, a
//! machine kind no driver makes, a driver that fails to plan, a `Declaration` the log's newest
//! refuses ([`control::fold::Ref::kept`]) and a relay that moves.
//! [`status`] prints how each host stands. [`render`] holds what each prints.
//!
//! The operator reaches the locket through a [`Reach`]: its endpoint, which presents the
//! locket's signature on the admission handshake, the log of its store hosts, and the blob store
//! it serves its closures from.

pub mod darwin;
pub mod evaluate;
pub mod follow;
pub mod machines;
pub mod observe;
pub mod plan;
pub mod provide;
pub mod publish;
mod reach;
pub mod render;
pub mod status;

#[cfg(test)]
mod locket;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use build::Evaluate;
use declaration::Locket;
use futures_util::future::join_all;
use identity::{Name, RelayUrl, Root, Seed};
use provider::{Action, Driver, Provider, Requirement};
use tokio::signal::unix::SignalKind;

pub use evaluate::Declared;
pub use machines::{Changed, Driven};
pub use observe::Observed;
pub use plan::Plan;
pub use provide::Provided;
pub use reach::Reach;

use crate::render::{Layout, Line, Live, Mark, Summary};

/// How long `deploy` serves the closures it publishes until a store host holds them.
pub const HOLD: Duration = Duration::from_secs(300);

/// How long `deploy` follows the hosts while nothing changes, and asks a store host it changed
/// for an answer.
pub const QUIET: Duration = Duration::from_secs(600);

/// How a command ends, as its exit code states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Every host runs its system; nothing failed.
    Converged,
    /// A build, a switch, a change or a section failed.
    Failed,
    /// The command line was refused.
    Usage,
    /// Hosts are still on their way, or the log did not answer.
    Unfinished,
    /// An interrupt ended the command; the hosts continue.
    Interrupted,
}

impl From<Exit> for u8 {
    fn from(exit: Exit) -> u8 {
        match exit {
            Exit::Converged => 0,
            Exit::Failed => 1,
            Exit::Usage => 2,
            Exit::Unfinished => 75,
            Exit::Interrupted => 130,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> ExitCode {
        ExitCode::from(u8::from(exit))
    }
}

impl From<control::Outcome> for Exit {
    fn from(outcome: control::Outcome) -> Exit {
        match outcome {
            control::Outcome::Converged => Exit::Converged,
            control::Outcome::Converging => Exit::Unfinished,
            control::Outcome::Failed => Exit::Failed,
        }
    }
}

/// A cargo feature of the operator's binary that links a module: the kinds of machine its
/// drivers make, and whether it links a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Feature {
    /// The feature's name.
    pub name: &'static str,
    /// The kinds of machine its drivers make.
    pub kinds: &'static [&'static str],
    /// Whether it links a provider.
    pub provides: bool,
}

/// What the operator's binary links: the providers and drivers of its modules, the core's
/// [`provider::Existing`] among the drivers, and each feature it was built without, which a
/// refusal names.
#[derive(Default)]
pub struct Linked<'a> {
    /// The providers.
    pub providers: Vec<&'a dyn Provider>,
    /// The drivers, one per kind.
    pub drivers: Vec<&'a dyn Driver>,
    /// The features the binary was built without.
    pub unlinked: Vec<Feature>,
}

impl std::fmt::Debug for Linked<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let providers: Vec<&str> = self.providers.iter().map(|p| p.name()).collect();
        let drivers: Vec<&str> = self.drivers.iter().map(|d| d.kind()).collect();
        f.debug_struct("Linked")
            .field("providers", &providers)
            .field("drivers", &drivers)
            .field("unlinked", &self.unlinked)
            .finish()
    }
}

impl<'a> Linked<'a> {
    /// Returns the driver of machines of `kind`.
    #[must_use]
    pub fn driver(&self, kind: &str) -> Option<&'a dyn Driver> {
        self.drivers
            .iter()
            .copied()
            .find(|driver| driver.kind() == kind)
    }

    /// Returns the feature that links a driver of `kind`, when the binary was built without it.
    #[must_use]
    pub fn feature_making(&self, kind: &str) -> Option<&'static str> {
        let mut unlinked = self.unlinked.iter();
        unlinked
            .find(|feature| feature.kinds.contains(&kind))
            .map(|feature| feature.name)
    }

    /// Returns the feature that links a provider, when the binary links none.
    #[must_use]
    pub fn feature_providing(&self) -> Option<&'static str> {
        let unlinked = self.unlinked.iter().find(|feature| feature.provides);
        unlinked
            .filter(|_| self.providers.is_empty())
            .map(|feature| feature.name)
    }
}

/// A refusal before anything changes, which a caller or a test tells apart.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The declaration against the log's newest `Declaration`: a move of the log to a host that
    /// holds no copy of it ([`control::Error::Unreplicated`]), or a topology or build the
    /// `Declaration` refuses.
    #[error(transparent)]
    Declaration(#[from] control::Error),
    /// A requirement no linked provider satisfies.
    #[error("no provider satisfies {}", listed(.requirements))]
    Unmet {
        /// The requirements, at least one, each with why the providers do not satisfy it.
        requirements: Vec<Unmet>,
        /// The feature that links a provider, when the binary links none.
        feature: Option<&'static str>,
    },
    /// A host's machine of a kind no linked driver makes.
    #[error("no driver makes machine `{kind}` of host `{host}`")]
    Unmade {
        /// The host.
        host: Name,
        /// The machine's kind.
        kind: String,
        /// The feature that links a driver of the kind, when the binary was built without it.
        feature: Option<&'static str>,
    },
    /// The declaration's relay differs from the one the log's newest `Declaration` states;
    /// `None` is n0's.
    #[error(
        "relay {} differs from {}, which the log's declaration states; moving the relay is not \
         built",
        relay(.declared.as_ref()),
        relay(.held.as_ref())
    )]
    Relay {
        /// The declaration's relay.
        declared: Option<RelayUrl>,
        /// The relay of the log's newest `Declaration`.
        held: Option<RelayUrl>,
    },
    /// Another `deploy` appended a `Declaration` after the one the plan read.
    #[error("superseded by another deploy")]
    Superseded,
    /// The plan read no log, and the log now holds a `Declaration`.
    #[error("the log holds a `Declaration` the plan did not read")]
    Unread,
    /// The plan changes something and standard input is no terminal to ask at.
    #[error("standard input is not a terminal")]
    Unasked,
}

impl Refusal {
    /// Returns what the refusal's reader can do, which [`render::failed`] prints after it.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        let feature = |feature: &str| format!("build `locket` with its cargo feature `{feature}`");
        match self {
            Refusal::Superseded => Some(String::from("run `locket diff` again")),
            Refusal::Unread => Some(String::from("run `locket deploy` again")),
            Refusal::Unasked => Some(String::from("pass `--yes` to deploy without the question")),
            Refusal::Unmet { feature: f, .. } | Refusal::Unmade { feature: f, .. } => {
                f.map(feature)
            }
            Refusal::Declaration(error) => error.help(),
            Refusal::Relay { .. } => None,
        }
    }
}

/// A requirement no linked provider satisfies.
///
/// Its [`Display`](std::fmt::Display) is the requirement, then each reason in parentheses after
/// the provider that gave it.
#[derive(Debug, Clone)]
pub struct Unmet {
    /// The requirement.
    pub requirement: Requirement,
    /// Each provider that holds the requirement's kind, by name, with why it does not satisfy it.
    pub reasons: Vec<(&'static str, Arc<dyn std::error::Error + Send + Sync>)>,
}

impl std::fmt::Display for Unmet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.requirement)?;
        for (i, (provider, reason)) in self.reasons.iter().enumerate() {
            let open = if i == 0 { " (" } else { "; " };
            write!(f, "{open}{provider}: {}", identity::Report::new(&**reason))?;
        }
        match self.reasons.is_empty() {
            true => Ok(()),
            false => f.write_str(")"),
        }
    }
}

/// Returns `requirements` joined by `, `.
fn listed(requirements: &[Unmet]) -> String {
    let listed: Vec<String> = requirements.iter().map(ToString::to_string).collect();
    listed.join(", ")
}

/// Returns `relay` as a refusal names it: in backticks, or n0's.
fn relay(relay: Option<&RelayUrl>) -> String {
    relay.map_or(String::from("n0's"), |relay| format!("`{relay}`"))
}

/// What a run does once it has planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// Prints the plan and changes nothing.
    Diff,
    /// Prints the plan, asks unless `yes`, and makes it.
    Deploy {
        /// The command line's consent to the plan as printed, reboots and deletions included.
        yes: bool,
    },
}

/// Returns the question `deploy` asks before a plan that `changes`, rebooting `reboots` and
/// deleting the machines of `deletes`; `None` when nothing changes or `yes` consented to it.
fn question(yes: bool, changes: bool, reboots: &[Name], deletes: &[Name]) -> Option<String> {
    if yes || !changes {
        return None;
    }
    let listed = |hosts: &[Name]| {
        let hosts: Vec<String> = hosts.iter().map(|host| format!("`{host}`")).collect();
        hosts.join(", ")
    };
    let mut question = String::from("make these changes");
    if !reboots.is_empty() {
        question += &format!(", rebooting {}", listed(reboots));
    }
    if !deletes.is_empty() {
        question += &format!(", deleting the machines of {}", listed(deletes));
    }
    Some(question + "?")
}

/// A run of the operator's pipeline over one locket: what it reads, and where nix's daemon
/// answers, which adds the closures it publishes and holds the images it creates machines from.
pub struct Deploy<'a> {
    /// The locket.
    pub locket: &'a Locket,
    /// The key.
    pub root: &'a Seed<Root>,
    /// The evaluation of the locket's systems.
    pub evaluate: &'a dyn Evaluate,
    /// The providers and drivers the binary links.
    pub linked: &'a Linked<'a>,
    /// The socket of nix's daemon.
    pub nix: PathBuf,
}

impl std::fmt::Debug for Deploy<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deploy")
            .field("locket", &self.locket.name())
            .field("linked", self.linked)
            .field("nix", &self.nix)
            .finish_non_exhaustive()
    }
}

/// What a run planned: what it declared, each driver's and each provider's plan, and the plan of
/// the hosts.
pub struct Planned<'a> {
    /// What the run declared.
    pub declared: Declared,
    /// Each driver's plan of its machines.
    pub driven: Driven<'a>,
    /// Each provider's plan.
    pub provided: Provided<'a>,
    /// The plan of the machines.
    pub plan: Plan,
}

impl std::fmt::Debug for Planned<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Planned")
            .field("driven", &self.driven)
            .field("provided", &self.provided)
            .field("plan", &self.plan)
            .finish_non_exhaustive()
    }
}

impl Planned<'_> {
    /// Returns whether a machine or a provider's account changes.
    #[must_use]
    pub fn changes(&self) -> bool {
        self.plan.changes() || self.provided.changes()
    }

    /// Returns the plan as `diff` prints it.
    #[must_use]
    pub fn render(&self, layout: &Layout) -> String {
        self.plan.render(&self.provided, layout)
    }
}

impl<'a> Deploy<'a> {
    /// Has each driver mark in place the machine of each host whose machine `driven` created or
    /// replaced and that has reported on the log as `log` folds it
    /// ([`provider::Host::reported`]), printing each change in `live`'s `table`. A mark that
    /// fails is a warning: the next run marks it.
    async fn mark(
        &self,
        declared: &Declared,
        driven: &Driven<'_>,
        log: &control::Folds,
        live: &Live,
        table: render::Table,
    ) {
        let required = plan::reported(declared, Some(log));
        let made: BTreeSet<&Name> = (driven.changes())
            .filter(|(_, host, change)| {
                matches!(change.action, Action::Create | Action::Replace)
                    && required
                        .hosts
                        .get(*host)
                        .is_some_and(|host| host.reported == Some(true))
            })
            .map(|(_, host, _)| host)
            .collect();
        if made.is_empty() {
            return;
        }
        let marking = machines::plan(&self.linked.drivers, &required).await;
        let changes = (marking.changes())
            .filter(|(_, host, change)| made.contains(host) && change.action == Action::Update);
        let applied = changes.map(|(driver, host, change)| {
            let applied = machines::apply(
                driver,
                &required,
                host,
                change,
                None,
                self.locket,
                self.root,
                live,
                table,
            );
            async move { (host, applied.await) }
        });
        for (host, applied) in join_all(applied).await {
            match applied {
                Ok(line) => live.print(&table.line(&line)),
                Err(error) => anstream::eprintln!(
                    "warning: {:?}",
                    error.context(format!("failed to mark the machine of `{host}` reported"))
                ),
            }
        }
    }

    /// Plans the locket against what `reach` reaches: evaluates it, observes the log and then
    /// plans each driver with whether each host has reported ([`plan::reported`]) while each
    /// provider plans, and decides the plan, with the host it brings in on this machine
    /// ([`darwin::brought_in`]).
    ///
    /// # Errors
    ///
    /// Evaluation failing, the log refusing the operator, and a [`Refusal`].
    pub async fn plan(&self, reach: &Reach) -> Result<Planned<'a>> {
        let mut declared = evaluate::evaluate(self.locket, self.root, self.evaluate).await?;
        plan::made(&declared, self.linked)?;
        let driving = async {
            let observed = observe::observe(reach, Path::new(&self.nix)).await?;
            let required = plan::reported(&declared, observed.log.as_ref());
            let driven = machines::plan(&self.linked.drivers, &required).await;
            anyhow::Ok((observed, required, driven))
        };
        let provided = provide::plan(&self.linked.providers, &declared.required);
        let (driving, provided) = tokio::join!(driving, provided);
        let (observed, required, driven) = driving?;
        declared.required = required;
        let mut plan = Plan::new(&declared, &observed, &driven, &provided, self.linked)?;
        let nodename = status::nodename();
        if let Some(host) = darwin::brought_in(&declared, &nodename, nix::Platform::CURRENT) {
            for planned in &mut plan.hosts {
                planned.brought_in |= planned.host == *host;
            }
        }
        Ok(Planned {
            declared,
            driven,
            provided,
            plan,
        })
    }

    /// Runs `verb` against the locket `reach` reaches, printing the plan and what follows it, and
    /// returns how the run ended.
    ///
    /// A provider whose plan fails is printed as its section's error and fails the run; the
    /// machines' outcome decides the exit code over it. A driver whose plan fails refuses the
    /// deploy. `diff` exits 0 or 1.
    ///
    /// # Errors
    ///
    /// Evaluation failing, a [`Refusal`], an image failing to fetch, the log refusing the
    /// append, and the closures failing to add.
    pub async fn run(&self, reach: &Reach, verb: Verb) -> Result<Exit> {
        let Planned {
            declared,
            driven,
            provided,
            plan,
        } = self.plan(reach).await?;
        let layout = Layout::stdout();
        let mut failed = BTreeSet::new();
        for (driver, plan) in &driven.plans {
            if let Err(error) = plan {
                render::failed(&format!("{}: ", driver.kind()), error);
                failed.insert(driver.kind());
            }
        }
        failed.extend(provided.refused());
        let unplanned = !failed.is_empty();
        for (provider, plan) in &provided.plans {
            if let Err(error) = plan {
                render::failed(&format!("{}: ", provider.name()), error);
                failed.insert(provider.name());
            }
        }
        anstream::print!("{}", plan.render(&provided, &layout));
        for note in &plan.notes {
            anstream::eprintln!("note: {note}");
        }
        let changes = plan.changes() || provided.changes();
        let Verb::Deploy { yes } = verb else {
            return Ok(if failed.is_empty() {
                Exit::Converged
            } else {
                Exit::Failed
            });
        };
        if unplanned {
            return Ok(Exit::Failed);
        }
        if let Some(question) = question(yes, changes, &plan.reboots, &plan.deletions())
            && !ask(question).await?
        {
            eprintln!("deploy cancelled");
            return Ok(Exit::Failed);
        }
        let brought_in = plan.hosts.iter().find(|planned| planned.brought_in);
        let mut names = provided.names();
        names.extend(brought_in.map(|planned| planned.host.as_str().into()));
        names.extend(
            driven
                .changes()
                .map(|(_, _, change)| change.object.as_str().into()),
        );
        let table = layout.table(&names);
        let live = Live::new(&layout);
        let mut summary = Summary {
            failed,
            ..Summary::default()
        };
        let mut interrupt = tokio::signal::unix::signal(SignalKind::interrupt())
            .context("failed to listen for an interrupt")?;
        let changed = driven.changed(&declared.required);
        let images = tempfile::tempdir_in(identity::file::large_temporary_dir())
            .context("failed to create a directory for the images")?;
        let (required, dir, live) = (&declared.required, images.path(), &live);
        let mut marks = Vec::new();
        // This machine is brought in before any machine changes, as a guest's needs its Mac's
        // system.
        if let Some(planned) = brought_in {
            let host = &planned.host;
            let line = darwin::bring_in(
                self.locket,
                self.root,
                Path::new(&self.nix),
                dir,
                host,
                &declared.hosts[host],
                live,
                table,
            );
            let line = (line.await).with_context(|| format!("failed to bring in host `{host}`"))?;
            live.print(&table.line(&line));
            marks.push(line.mark);
        }
        // Machines are deleted, the providers' plans applied, then machines made, each stage's
        // changes at once while every image is fetched and decompressed; each stage prints in the
        // plan's order.
        let changes = |deletes: bool| {
            let changes = driven.changes();
            changes.filter(move |(_, _, change)| (change.action == Action::Delete) == deletes)
        };
        let apply = |driver, host, change, image| async move {
            let applied = machines::apply(
                driver,
                required,
                host,
                change,
                image,
                self.locket,
                self.root,
                live,
                table,
            );
            match applied.await {
                Ok(line) => (driver.kind(), vec![line], Ok(())),
                Err(error) => (driver.kind(), Vec::new(), Err(error)),
            }
        };
        let building = changes(false).map(|(driver, host, change)| async move {
            let image = machines::image(
                self.evaluate,
                self.locket,
                Path::new(&self.nix),
                dir,
                host,
                change,
                live,
                table,
            );
            (driver, host, change, image.await)
        });
        let provide = (provided.plans.iter())
            .filter_map(|(provider, plan)| Some((*provider, plan.as_ref().ok()?)))
            .filter(|(_, plan)| !plan.changes.is_empty())
            .map(|(provider, plan)| async move {
                let (lines, applied) = provide::apply(provider, required, plan, live, table).await;
                (provider.name(), lines, applied)
            });
        let mut settle = |applied: Vec<(&'static str, Vec<Line>, Result<()>)>| {
            for (section, lines, applied) in applied {
                for line in lines {
                    live.print(&table.line(&line));
                    marks.push(line.mark);
                }
                if let Err(error) = applied {
                    render::failed(&format!("{section}: "), &error);
                    summary.failed.insert(section);
                }
            }
        };
        let deleting = async {
            let deleted =
                changes(true).map(|(driver, host, change)| apply(driver, host, change, None));
            settle(join_all(deleted).await);
            settle(join_all(provide).await);
        };
        let (built, ()) = tokio::join!(join_all(building), deleting);
        let made = built
            .into_iter()
            .map(|(driver, host, change, image)| async move {
                match image {
                    Ok(image) => apply(driver, host, change, image).await,
                    Err(error) => (driver.kind(), Vec::new(), Err(error)),
                }
            });
        settle(join_all(made).await);
        drop(images);
        let mut daemon = nix::Daemon::connect(&self.nix)
            .await
            .context("failed to connect to nix's daemon")?;
        summary.changes = marks.into_iter().collect();
        let published = publish::publish(reach, &declared, &plan, &mut daemon, &changed).await?;
        let waited = follow::follow(reach, &published, &changed, &layout, interrupt.recv()).await?;
        self.mark(&declared, &driven, &published.folds, live, table)
            .await;
        summary.hosts = waited.marks;
        let skipped = (plan.hosts.iter())
            .filter_map(|planned| Some((&planned.host, planned.skipped.as_deref()?)));
        for (host, error) in skipped {
            anstream::eprintln!("warning: host `{host}`: {}", plan::skipped(error));
            summary.hosts.extend([Mark::Left]);
        }
        eprintln!("{summary}");
        let exit = waited.exit;
        Ok(match exit {
            Exit::Converged
                if !summary.failed.is_empty() || summary.changes.of(Mark::Failed) > 0 =>
            {
                Exit::Failed
            }
            Exit::Converged if summary.hosts.of(Mark::Left) > 0 => Exit::Unfinished,
            exit => exit,
        })
    }
}

/// Asks `question` on the terminal, and returns whether the answer is `y` or `yes`.
///
/// # Errors
///
/// [`Refusal::Unasked`] when standard input is no terminal; standard input failing to read.
async fn ask(question: String) -> Result<bool> {
    let read = tokio::task::spawn_blocking(move || {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            return Err(Refusal::Unasked.into());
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
