//! deploy: the operator's pipeline from a locket's files to switched hosts, which `locket diff`,
//! `locket deploy`, `locket status` and `locket build` run.
//!
//! [`Deploy`] holds what a run reads: the locket, the key, the evaluation of the locket's systems
//! ([`build::Evaluate`]), and the providers and drivers the operator's binary links
//! ([`Linked`]). [`Deploy::run`] runs its stages, one module each:
//!
//! | Stage | Does |
//! |---|---|
//! | [`evaluate`] | Evaluates each host's system and configuration, the topology and what the locket requires |
//! | [`observe`] | Folds the log and reads each host's machine through its driver |
//! | [`provide`] | Plans each provider against the requirements, and applies a plan |
//! | [`plan`] | Decides, purely, what the declaration changes against what was observed: [`Plan`] |
//! | [`create`] | Builds the images of absent machines and has their drivers make them |
//! | [`publish`] | Adds each system's closure, appends the `Declaration` and its jobs, and serves the closures until a store host holds them |
//! | [`follow`] | Follows the hosts until each runs its system or fails |
//!
//! [`Verb::Diff`] evaluates, observes, plans and prints the plan; [`Verb::Deploy`] asks when the
//! plan changes something, then builds the images, applies each provider's plan, observes the
//! machines again, creates those absent, publishes and follows. Before anything changes a run
//! refuses ([`Refusal`]) a requirement no provider satisfies, a machine kind no driver makes, a
//! `Declaration` the log's newest refuses ([`control::fold::Ref::kept`]) and a relay that moves.
//! [`status`] prints how each host stands, and [`job`] submits what `locket build` is given.
//! [`render`] holds what each prints.
//!
//! The operator reaches the locket through a [`Reach`]: its endpoint, which presents the
//! locket's signature on the admission handshake, the log of its store hosts, and the blob store
//! it serves its closures from.

pub mod create;
pub mod evaluate;
pub mod follow;
pub mod job;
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

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result};
use build::Evaluate;
use declaration::Locket;
use identity::{Name, RelayUrl, Root, Seed};
use provider::{Driver, Provider, Requirement};
use tokio::signal::unix::SignalKind;

pub use evaluate::Declared;
pub use observe::Observed;
pub use plan::Plan;
pub use provide::Provided;
pub use reach::Reach;

use crate::render::{Layout, Mark, Summary};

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
        /// The requirements, at least one.
        requirements: Vec<Requirement>,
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
    /// The log answered once the plan was made, against nothing, holding a `Declaration`.
    #[error(
        "the log answered once the plan was made, holding a `Declaration` the plan did not read; \
         deploy again"
    )]
    Unread,
    /// The plan changes something and standard input is no terminal to ask at.
    #[error("standard input is not a terminal")]
    Unasked {
        /// The flags that deploy without the question, as help.
        help: &'static str,
    },
}

impl Refusal {
    /// Returns what the refusal's reader can do, which [`render::failed`] prints after it.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        let feature = |feature: &str| format!("build `locket` with its cargo feature `{feature}`");
        match self {
            Refusal::Superseded => Some(String::from("run `locket diff` again")),
            Refusal::Unasked { help } => Some((*help).to_owned()),
            Refusal::Unmet { feature: f, .. } | Refusal::Unmade { feature: f, .. } => {
                f.map(feature)
            }
            Refusal::Declaration(error) => error.help(),
            Refusal::Relay { .. } | Refusal::Unread => None,
        }
    }
}

/// Returns `requirements` joined by `, `.
fn listed(requirements: &[Requirement]) -> String {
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
    /// Prints the plan, asks unless the command line consented, and makes it.
    Deploy(Consent),
}

/// What the command line consented to without the question: the changes (`--yes`), and a
/// reboot (`--reboot`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Consent {
    /// The plan's changes.
    pub changes: bool,
    /// A host's reboot into its new system.
    pub reboots: bool,
}

impl Consent {
    /// Returns the question to ask before a plan that `changes` and reboots `reboots`, with the
    /// help that names the flags that skip it; `None` when nothing is asked.
    fn question(self, changes: bool, reboots: &[Name]) -> Option<(String, &'static str)> {
        if reboots.is_empty() || self.reboots {
            return (changes && !self.changes).then(|| {
                let help = "pass `--yes` to deploy without the question";
                (String::from("make these changes?"), help)
            });
        }
        let hosts: Vec<String> = reboots.iter().map(|host| format!("`{host}`")).collect();
        let question = format!("make these changes, rebooting {}?", hosts.join(", "));
        Some((
            question,
            "pass `--yes --reboot` to deploy and reboot without the question",
        ))
    }
}

/// A run of the operator's pipeline over one locket: what it reads, and where nix's daemon
/// answers, which adds the closures it publishes and builds the images it creates machines from.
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

/// What a run planned: what it declared, each host's driver, each provider's plan, and the plan
/// of the machines.
pub struct Planned<'a> {
    /// What the run declared.
    pub declared: Declared,
    /// Each host's driver, by name.
    pub drivers: BTreeMap<Name, &'a dyn Driver>,
    /// Each provider's plan.
    pub provided: Provided<'a>,
    /// The plan of the machines.
    pub plan: Plan,
}

impl std::fmt::Debug for Planned<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Planned")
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
    /// Plans the locket against what `reach` reaches: evaluates it, observes the log and each
    /// host's machine while each provider plans, and decides the plan.
    ///
    /// # Errors
    ///
    /// Evaluation failing, the log refusing the operator, and a [`Refusal`].
    pub async fn plan(&self, reach: &Reach) -> Result<Planned<'a>> {
        let declared = evaluate::evaluate(self.locket, self.root, self.evaluate).await?;
        let drivers = plan::drivers(&declared, self.linked)?;
        let (observed, provided) = tokio::join!(
            observe::observe(reach, &declared, &drivers, Path::new(&self.nix)),
            provide::plan(&self.linked.providers, &declared.required),
        );
        let plan = Plan::new(&declared, &observed?, &provided, self.linked)?;
        Ok(Planned {
            declared,
            drivers,
            provided,
            plan,
        })
    }

    /// Runs `verb` against the locket `reach` reaches, printing the plan and what follows it, and
    /// returns how the run ended.
    ///
    /// A provider whose plan fails is printed as its section's error and fails the run; the
    /// machines' outcome decides the exit code over it. `diff` exits 0 or 1.
    ///
    /// # Errors
    ///
    /// Evaluation failing, a [`Refusal`], the log refusing the append, and the closures failing
    /// to add.
    pub async fn run(&self, reach: &Reach, verb: Verb) -> Result<Exit> {
        let Planned {
            declared,
            drivers,
            provided,
            plan,
        } = self.plan(reach).await?;
        let layout = Layout::stdout();
        let mut failed = BTreeSet::new();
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
        let Verb::Deploy(consent) = verb else {
            return Ok(if failed.is_empty() {
                Exit::Converged
            } else {
                Exit::Failed
            });
        };
        if let Some((question, help)) = consent.question(changes, &plan.reboots)
            && !ask(question, help).await?
        {
            eprintln!("deploy cancelled");
            return Ok(Exit::Failed);
        }
        let mut daemon = nix::Daemon::connect(&self.nix)
            .await
            .context("failed to connect to nix's daemon")?;
        let absent = plan.absent();
        let mut images =
            create::images(&declared, self.evaluate, self.locket, &absent, &mut daemon).await?;
        let mut summary = Summary {
            failed,
            ..Summary::default()
        };
        let mut interrupt = tokio::signal::unix::signal(SignalKind::interrupt())
            .context("failed to listen for an interrupt")?;
        let table = provided.table(&layout);
        let mut marks = Vec::new();
        let mut changed = false;
        for (provider, plan) in &provided.plans {
            let Ok(plan) = plan else { continue };
            if plan.changes.is_empty() {
                continue;
            }
            changed = true;
            let applied = provide::apply(*provider, &declared.required, plan, &table).await;
            match applied {
                Ok(applied) => marks.extend(applied),
                Err(error) => {
                    render::failed(&format!("{}: ", provider.name()), &error);
                    summary.failed.insert(provider.name());
                }
            }
        }
        summary.changes = marks.into_iter().collect();
        let machines = observe::machines(&declared, &drivers).await;
        let absent: Vec<Name> = machines
            .iter()
            .filter(|(_, machine)| matches!(machine, Ok(observe::Machine::Absent)))
            .map(|(host, _)| host.clone())
            .collect();
        images
            .extend(&declared, self.evaluate, self.locket, &absent, &mut daemon)
            .await?;
        let created = create::machines(
            &declared,
            &drivers,
            self.locket,
            self.root,
            &images,
            &absent,
        )
        .await?;
        changed |= !created.is_empty();
        drop(images);
        let published = publish::publish(reach, &declared, &plan, &mut daemon, changed).await?;
        let waited = follow::follow(reach, &published, &layout, interrupt.recv()).await?;
        summary.hosts = waited.marks;
        eprintln!("{summary}");
        let exit = waited.exit;
        Ok(match exit {
            Exit::Converged
                if !summary.failed.is_empty() || summary.changes.of(Mark::Failed) > 0 =>
            {
                Exit::Failed
            }
            exit => exit,
        })
    }
}

/// Asks `question` on the terminal, and returns whether the answer is `y` or `yes`.
///
/// # Errors
///
/// [`Refusal::Unasked`], with `help`, when standard input is no terminal; standard input failing
/// to read.
async fn ask(question: String, help: &'static str) -> Result<bool> {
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
