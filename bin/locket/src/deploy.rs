//! The deploy: computes one declaration from the locket's files, shows the plan, and applies it
//! if the person consents.
//!
//! [`deploy()`] reads state, decides, then acts:
//!
//! 1. [`Declaring::read`]: nix evaluates the files once
//!    ([`Nix::evaluate`](crate::nix::Nix::evaluate)), and each app's flake. The declaration is
//!    computed from them, the release, and the keys derived from the root key. Each host's system
//!    and each app is a store path with the derivation that builds it, so nothing needs to be
//!    built to compute the declaration. An error here changes nothing, because the operator's
//!    kernel has not started.
//! 2. [`Observed::read`]: the operator's kernel finds the running declaration from the hosts and
//!    the log, and sends it to each host that does not have it ([`Operator::running`]). It also
//!    reads each host's status, which shows whether this Mac is installed and the addresses of
//!    hosts that no provider lists, and whether an attempt at the running declaration's serial
//!    was rejected. The new declaration gets the serial after the running one.
//! 3. [`Plan::ask`]: each provider is asked for its plan, except a machine provider whose host
//!    has no declaration; that provider is asked after the host receives one. The [`Plan`] is
//!    shown.
//! 4. [`Deploy::run`]: applies the plan in a fixed sequence, unless the command is `diff` or a
//!    provider returned no plan. An action that fails stops only the actions that need it, and
//!    the deploy then ends failed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use backon::Retryable as _;
use bytes::Bytes;
use futures::stream::{self, BoxStream, StreamExt as _, TryStreamExt as _};
use identity::{Credential, Names, Root, Seed};
use kernel::{Kernel, Message};
use log::Put;
use manifest::{Evaluated, Keys, Manifest};
use schema::declaration::{Component, Declaration, Platform, Signed};
use schema::kernel::Status;
use schema::log::Log as _;
use schema::nix::{COPY, Import, Missing, StorePath};
use schema::provider::{Change, Stated};
use schema::{Event as _, Name, Transient as _, native};
use tokio::time::Instant;
use tokio_util::io::ReaderStream;

use crate::line::{Line, elapsed};
use crate::nix::Nix;
use crate::operator::Running;
use crate::operator::{self, ASK, BACKOFF, HANDED, Opened, ask, reached, retried};
use crate::plan::{self, Awaiting, Plan, Planned, Providers, Stating};
use crate::watch::{self, QUIET};
use crate::{Address, Exit, Machine, Operator, Within, darwin, key};

/// How a person consents to a deploy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Consent {
    /// Shows what would change, and changes nothing: `diff`.
    Diff,
    /// Asks at the terminal before anything changes.
    Ask,
    /// Applies the changes as shown without asking: `--yes`.
    Yes,
}

/// An error that stops the command.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The files do not produce a valid declaration.
    #[error(transparent)]
    Manifest(manifest::Error),
    /// Nix fails to evaluate the files, or an app's flake.
    #[error("failed to evaluate the locket with nix")]
    Nix(#[source] crate::nix::Error),
    /// The log does not respond, and no other source shows what is running, or a declaration
    /// is being published.
    #[error("the log is unreachable")]
    Unreachable(#[source] log::Error),
    /// Neither any host nor the operator's kernel has a declaration.
    #[error("no declaration has been published")]
    Undeclared,
    /// The deploy would change something, and standard input is not a terminal to ask at.
    #[error("cannot ask for confirmation: standard input is not a terminal")]
    Unasked,
    /// The person did not consent.
    #[error("deploy cancelled")]
    Cancelled,
    /// Another deploy published a declaration after the one this deploy read.
    #[error("another deploy published a newer declaration")]
    Superseded,
    /// This machine has the name of a Mac in the files that is to be installed, but has a
    /// different platform.
    #[error("this machine is `{host}`, configured as {stated}, but its system is {machine}")]
    Platform {
        /// The host.
        host: Name,
        /// The host's platform, as configured in the files.
        stated: Platform,
        /// This machine's nix system.
        machine: String,
    },
    /// This machine is not a host of any locket, and `-C` was not given.
    #[error("this machine is not a host of any locket")]
    Unfound,
    /// The command names a locket other than the one this machine is a host of.
    #[error("this machine is a host of `{member}`, not `{named}`")]
    Foreign {
        /// The locket the command names.
        named: Name,
        /// The locket this machine is a host of.
        member: Name,
    },
    /// Another deploy of the locket is running on this machine.
    #[error("another deploy of `{0}` is running on this machine")]
    Locked(Name),
}

impl Refusal {
    /// Returns a suggestion for fixing the error, printed after it as `help:`.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        match self {
            Refusal::Unasked => Some("pass `--yes` to apply the changes without asking".to_owned()),
            Refusal::Unfound => Some("pass `-C <DIR>` with the locket's directory".to_owned()),
            Refusal::Superseded => Some("run `locket deploy` again".to_owned()),
            Refusal::Manifest(error) => error.help(),
            _ => None,
        }
    }
}

/// Deploys the locket `locket` from the files `within` finds, or the only locket they declare,
/// from `machine` using its root key. Computes the declaration and shows the plan. If `consent`
/// allows, applies the plan and follows every host until it runs the declaration. Writes output
/// to `out` and asks for confirmation at `machine`'s terminal.
///
/// # Errors
///
/// Returns a [`Refusal`] before anything outside the locket changes, and the errors of the key,
/// the files, the kernel, the log and `out`.
pub(crate) async fn deploy(
    machine: &Machine,
    within: &Within,
    locket: Option<&Name>,
    consent: Consent,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let started = Instant::now();
    let root = key::read(machine)?;
    let declaring = Declaring::read(&root, within, locket, machine).await?;
    let operator = Operator::new(&root, Address::from(&declaring.opened.locket), machine);
    let _held = operator.lock()?;
    let kernel = operator.kernel(declaring.command.clone()).await?;
    let observed = Observed::read(&operator, &kernel).await?;
    let mut declared = declaring.declared.clone();
    declared.declaration.serial = observed.serial();
    let manifest = declaring.manifest();
    let stating = Stating {
        running: observed.declaration(),
        declared: &declared,
        keys: &declaring.keys,
        manifest: &manifest,
        held: observed.addresses(),
        bring_in: observed.bring_in(&declaring.opened.locket, operator.machine())?,
        holding: observed.holding(),
    };
    let providers = Providers {
        kernel: &kernel,
        command: &declaring.command,
        accounts: &declaring.opened.directory.files.accounts,
    };
    let plan = Plan::ask(providers, &stating)
        .await
        .map_err(Refusal::Manifest)?;
    write!(out, "{plan}")?;
    if observed.rejected && !plan.declares() {
        let text = format!(
            "serial {} was rejected; signing the declaration again as serial {}",
            declared.declaration.serial - 1,
            declared.declaration.serial,
        );
        writeln!(out, "{}", Line::note(text))?;
    }
    let mut deploy = Deploy {
        kernel: &kernel,
        operator: &operator,
        plan,
        stating: &stating,
        providers,
        running: observed.running.clone(),
        directory: &declaring.opened.directory.path,
        images: BTreeMap::new(),
        answered: BTreeMap::new(),
    };
    let exit = if deploy.plan.failed() {
        Exit::Failed
    } else if consent == Consent::Diff {
        Exit::Converged
    } else {
        deploy.run(&observed, consent, out).await?
    };
    if consent != Consent::Diff {
        let line = match exit {
            Exit::Converged => Line::status(
                "Finished",
                format!("deploy in {}", elapsed(started.elapsed())),
            ),
            Exit::Unfinished => Line::warning(format!(
                "deploy unfinished: no host changed for {}",
                elapsed(QUIET)
            )),
            _ => Line::error("deploy failed"),
        };
        writeln!(out, "{line}")?;
    }
    Ok(exit)
}

/// The contents of the files, read before the operator's kernel starts: the locket's files as
/// evaluated by nix, the release, the components of the operator's kernel, the keys derived for
/// the hosts, and the declaration without a serial.
#[derive(Debug)]
struct Declaring {
    opened: Opened,
    evaluated: Evaluated,
    release: BTreeMap<Name, manifest::Stated>,
    command: BTreeMap<Name, Component>,
    keys: Keys,
    declared: manifest::Declared,
}

impl Declaring {
    /// Reads the files that `within` finds for the locket `locket`, or the only locket they
    /// declare, with the root key `root`, evaluated by nix on `machine`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Nix`] if nix fails and [`Refusal::Manifest`] if the files are invalid,
    /// and the errors of the release and of opening the sealed files.
    async fn read(
        root: &Seed<Root>,
        within: &Within,
        locket: Option<&Name>,
        machine: &Machine,
    ) -> Result<Declaring> {
        let directory = &within.files()?;
        let nix = machine.nix();
        let printed = nix.evaluate(directory).await.map_err(Refusal::Nix)?;
        let opened = Opened::read(directory, &printed.lockets, locket)?;
        let mut evaluated = Evaluated::hosts(&printed).map_err(Refusal::Manifest)?;
        for (name, source) in manifest::apps(&opened.locket).map_err(Refusal::Manifest)? {
            let app = nix.app(&source).await.map_err(Refusal::Nix)?;
            evaluated.apps.insert(name, app);
        }
        let release = machine.release.clone()?.stated()?;
        let tokens = opened.directory.tokens(root)?;
        let files = &opened.directory.files;
        let command = manifest::command(files, &release, &tokens).map_err(Refusal::Manifest)?;
        let stated = Manifest::new(files, &opened.locket, &release, &evaluated);
        let (secrets, _) = stated.secrets().map_err(Refusal::Manifest)?;
        let keys = Keys {
            credentials: credentials(root, &opened.locket),
            sealed: opened
                .directory
                .sealed(root, &opened.seed(root), &secrets)?,
        };
        let declared = stated.declare(&keys).map_err(Refusal::Manifest)?;
        Ok(Declaring {
            opened,
            evaluated,
            release,
            command,
            keys,
            declared,
        })
    }

    /// Returns the manifest of the files.
    fn manifest(&self) -> Manifest<'_> {
        let files = &self.opened.directory.files;
        Manifest::new(files, &self.opened.locket, &self.release, &self.evaluated)
    }
}

/// The state of the locket that a deploy reads before planning: the running declaration, the
/// serial each responding host has stored, each host's latest status, and whether an attempt at
/// the running serial was rejected.
#[derive(Debug)]
pub(crate) struct Observed {
    /// The running declaration; `None` before the locket's first deploy.
    pub(crate) running: Option<Running>,
    /// The serial of the declaration each responding host has stored, if any.
    pub(crate) serials: BTreeMap<Name, Option<u64>>,
    /// Each host's latest status in the log.
    pub(crate) statuses: BTreeMap<Name, Status>,
    /// Whether the log records a rejected attempt at the running declaration's serial: a build
    /// of a store path that a host has, or a host's switch.
    pub(crate) rejected: bool,
}

impl Observed {
    /// Reads the state through `operator`'s kernel `kernel`: the hosts and the log, and, if a
    /// declaration is running and the log responded, each status and rejected attempt in the
    /// log. Before the locket's first deploy there is no log to read.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Operator::running`], and [`Refusal::Unreachable`] if the log
    /// does not respond.
    async fn read(operator: &Operator<'_>, kernel: &Kernel) -> Result<Observed> {
        let (running, serials) = operator.running(kernel).await?;
        let logged = running.as_ref().filter(|running| running.logged.is_some());
        let (statuses, rejected) = match logged {
            Some(running) => {
                let statuses = reached(watch::statuses(kernel.log()))
                    .await
                    .map_err(Refusal::Unreachable)?;
                (
                    statuses,
                    watch::rejected(kernel, &running.declaration).await?,
                )
            }
            None => (BTreeMap::new(), false),
        };
        Ok(Observed {
            running,
            serials,
            statuses,
            rejected,
        })
    }

    /// Returns the running declaration.
    fn declaration(&self) -> Option<&Declaration> {
        self.running.as_ref().map(|running| &running.declaration)
    }

    /// Returns the serial of the new declaration: one more than the running declaration's, or 1.
    fn serial(&self) -> u64 {
        self.declaration()
            .map_or(1, |declaration| declaration.serial + 1)
    }

    /// Returns the hosts that responded with a stored declaration.
    fn holding(&self) -> BTreeSet<Name> {
        let holding = self.serials.iter().filter(|(_, serial)| serial.is_some());
        holding.map(|(host, _)| host.clone()).collect()
    }

    /// Returns each host's addresses from its kernel's status.
    fn addresses(&self) -> BTreeMap<Name, Vec<String>> {
        let held = self.statuses.iter().map(|(host, status)| {
            let addresses = status.addresses.iter().map(ToString::to_string);
            (host.clone(), addresses.collect())
        });
        held.collect()
    }

    /// Returns the host of `locket` to install on `machine`: a person's Mac with `machine`'s
    /// name, whose kernel has not published a status.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Platform`] if `machine` does not have that host's platform.
    fn bring_in(&self, locket: &manifest::Locket, machine: &Machine) -> Result<Option<Name>> {
        let reported: BTreeSet<Name> = self.statuses.keys().cloned().collect();
        let brought = darwin::brought_in(locket, &machine.name, &machine.system, &reported)?;
        Ok(brought.cloned())
    }
}

/// The state the actions of a deploy act on, and the results they record as they run.
struct Deploy<'a> {
    /// The operator's kernel.
    kernel: &'a Kernel,
    /// The operator.
    operator: &'a Operator<'a>,
    /// The plan shown, with its records as last planned again, and each late plan.
    plan: Plan,
    /// The inputs the plan was computed from.
    stating: &'a Stating<'a>,
    /// The providers the operator's kernel asks.
    providers: Providers<'a>,
    /// The declaration the hosts are moved to: the running one, until the plan's is signed.
    running: Option<Running>,
    /// The locket's directory, whose flake declares each platform's image.
    directory: &'a Path,
    /// The image file of each platform built so far, or `None` where the build failed.
    images: BTreeMap<Platform, Option<PathBuf>>,
    /// Each host that accepted the declaration sent to it, with the addresses in its response.
    answered: BTreeMap<Name, Vec<String>>,
}

impl Deploy<'_> {
    /// Applies the plan, given the `observed` state and the person's `consent`: asks the person,
    /// installs this Mac, builds the images and creates the machines, applies the buckets'
    /// changes, plans the records again once each pending hostname's edge has its machine or the
    /// declaration, applies the records' and the accounts' changes, signs the declaration, sends
    /// it to each host that is behind ([`hand_order`]), copies to each builder, publishes, and
    /// follows the hosts. A host whose machine was not created is not sent the declaration, and
    /// the publish waits for every copy. Returns [`Exit::Failed`] if an action failed or did not
    /// run, and otherwise how following the hosts ended.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Cancelled`] and [`Refusal::Unasked`] if the person does not consent,
    /// [`Refusal::Superseded`] if another deploy published first, and the errors of the
    /// kernel, the log and `out`.
    async fn run(
        &mut self,
        observed: &Observed,
        consent: Consent,
        out: &mut (dyn Write + Send),
    ) -> Result<Exit> {
        let signs = signs(&self.plan, observed);
        if consent == Consent::Ask && (self.plan.changes() || observed.rejected) {
            self.ask().await?;
        }
        let mut failed = false;
        let mut lost = BTreeSet::new();
        if let Some(host) = self.plan.bring_in.clone()
            && !self.bring_in(&host, out).await?
        {
            failed = true;
            lost.insert(host);
        }
        failed |= !self.create(0, &mut lost, out).await?;
        failed |= !applied(self.providers, &self.plan.buckets, out).await?;
        let mut handed = BTreeSet::new();
        let mut replanned = if self.plan.pending.is_empty() {
            Some(applied(self.providers, &self.plan.records, out).await?)
        } else {
            self.replan(&lost, &handed, out).await?
        };
        failed |= !applied(self.providers, &self.plan.accounts, out).await?;
        if signs {
            let serial = self.plan.declaration.serial;
            let line = Line::status("Signing", format!("declaration (serial {serial})"));
            writeln!(out, "{line}")?;
            self.sign()?;
        }
        let declaration = self.current().declaration.clone();
        let makes = self.plan.makes();
        let pending = (self.plan.pending.iter())
            .map(|pending| pending.host.clone())
            .filter(|host| !makes.contains_key(host));
        let hosts: BTreeSet<Name> = behind(&declaration, &observed.serials)
            .chain(pending)
            .collect();
        for host in hand_order(&hosts, &self.plan.awaiting) {
            if lost.contains(&host) || self.plan.awaits(&host).is_some() {
                continue;
            }
            let line = Line::status("Sending", format!("declaration to {host}"));
            writeln!(out, "{line}")?;
            self.hand(&host).await;
            handed.insert(host.clone());
            let late = self
                .plan
                .awaiting
                .iter()
                .filter(|awaiting| awaiting.host == host);
            for asked in late
                .map(|awaiting| awaiting.asked.clone())
                .collect::<Vec<_>>()
            {
                if self.machines(&asked, out).await? {
                    let from = self.plan.machines.len() - 1;
                    failed |= !self.create(from, &mut lost, out).await?;
                } else {
                    failed = true;
                }
            }
            if replanned.is_none() {
                replanned = self.replan(&lost, &handed, out).await?;
            }
        }
        failed |= replanned != Some(true) || handed.len() < hosts.len();
        let builders = (declaration.builders.iter())
            .filter(|builder| declaration.builds(builder).next().is_some());
        let mut copied = true;
        for builder in builders {
            if hosts.contains(builder) && !handed.contains(builder) {
                copied = false;
                continue;
            }
            let line = Line::status("Copying", format!("derivations to {builder}"));
            writeln!(out, "{line}")?;
            copied &= self.copy(builder, out).await?;
        }
        if !copied {
            return Ok(Exit::Failed);
        }
        let published = (observed.running.as_ref()).is_some_and(|running| running.published);
        if signs || !published {
            let serial = self.current().declaration.serial;
            let line = Line::status("Publishing", format!("declaration (serial {serial})"));
            writeln!(out, "{line}")?;
            publish(self.operator, self.kernel, self.current()).await?;
        }
        let unhanded: BTreeSet<Name> = hosts.difference(&handed).cloned().collect();
        let followed = watch::follow(self.kernel, &declaration, &unhanded, out).await?;
        Ok(if failed { Exit::Failed } else { followed })
    }

    /// Asks the person the plan's question at the terminal.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Unasked`] if there is no terminal, and [`Refusal::Cancelled`] unless
    /// the person answers yes.
    async fn ask(&self) -> Result<()> {
        let machine = self.operator.machine();
        let prompt = format!("{} [y/N] ", self.plan.question());
        let answer = machine.line(prompt, true).await;
        let answer = answer.context("failed to read the answer")?;
        let answer = answer.ok_or(Refusal::Unasked)?;
        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Ok(()),
            _ => Err(Refusal::Cancelled.into()),
        }
    }

    /// Builds the image of each platform that a change in the plan's machines, from the account
    /// at `from` on, creates a NixOS host from, then has each change applied. Adds to `lost` each
    /// host whose machine was not created. Writes each outcome to `out`. Returns whether every
    /// image was built and every change applied.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn create(
        &mut self,
        from: usize,
        lost: &mut BTreeSet<Name>,
        out: &mut (dyn Write + Send),
    ) -> Result<bool> {
        let changes: Vec<(usize, Change)> = (self.plan.machines.iter().enumerate().skip(from))
            .flat_map(|(index, planned)| {
                let changes = planned.plan.as_deref().unwrap_or_default();
                changes.iter().map(move |change| (index, change.clone()))
            })
            .collect();
        let platforms: BTreeSet<Platform> = (changes.iter())
            .filter_map(|(_, change)| self.plan.image(change))
            .collect();
        let mut all = true;
        for platform in platforms {
            if self.images.contains_key(&platform) {
                continue;
            }
            let line = Line::status("Building", format!("image for {platform}"));
            writeln!(out, "{line}")?;
            let machine = self.operator.machine();
            let image = image(machine, self.directory, platform, out).await?;
            all &= image.is_some();
            self.images.insert(platform, image);
        }
        for (index, change) in changes {
            let image = match self.plan.image(&change) {
                Some(platform) => match &self.images[&platform] {
                    Some(image) => Some(image.clone()),
                    None => {
                        all = false;
                        lost.extend(plan::made(&change));
                        continue;
                    }
                },
                None => None,
            };
            let streams = || vec![read(image.as_deref())];
            let planned = &self.plan.machines[index];
            if !self.providers.apply(planned, &change, streams, out).await? {
                all = false;
                lost.extend(plan::made(&change));
            }
        }
        Ok(all)
    }

    /// Plans the records again and applies their changes, once the host of each pending
    /// hostname has its machine created or has been sent the declaration: in `handed`, or with
    /// its machine created by the plan and not in `lost`. Returns `None` until then, and
    /// otherwise whether the records were planned again and every change applied.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn replan(
        &mut self,
        lost: &BTreeSet<Name>,
        handed: &BTreeSet<Name>,
        out: &mut (dyn Write + Send),
    ) -> Result<Option<bool>> {
        let makes = self.plan.makes();
        let ready = |host: &Name| {
            handed.contains(host) || (makes.contains_key(host) && !lost.contains(host))
        };
        if !self.plan.pending.iter().all(|pending| ready(&pending.host)) {
            return Ok(None);
        }
        if !self.records(out).await? {
            return Ok(Some(false));
        }
        Ok(Some(
            applied(self.providers, &self.plan.records, out).await?,
        ))
    }

    /// Returns the declaration the hosts are moved to.
    fn current(&self) -> &Running {
        self.running
            .as_ref()
            .expect("a declaration runs, or is signed before a step that brings the hosts to it")
    }

    /// Installs `host` on this Mac, with the system and credential configured for it in the
    /// files. Writes the outcome to `out` and returns whether the install succeeded.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`, and an error if the files configure no system for `host`.
    async fn bring_in(&self, host: &Name, out: &mut (dyn Write + Send)) -> Result<bool> {
        writeln!(
            out,
            "{}",
            Line::status("Building", format!("system for {host}"))
        )?;
        let system = (self.stating.declared.declaration.hosts.get(host))
            .and_then(|stated| stated.system.as_ref())
            .with_context(|| format!("no system configured for `{host}`"))?;
        let credential = self.stating.keys.credentials[host].to_bytes().to_vec();
        let machine = self.operator.machine();
        let installed = match machine.nix().build(&system.derivation).await {
            Ok(system) => {
                writeln!(
                    out,
                    "{}",
                    Line::status("Activating", format!("{host} with sudo"))
                )?;
                (darwin::activate(machine, &system, &credential).await).map(|()| system)
            }
            Err(error) => Err(error),
        };
        writeln!(out, "{}", darwin::installed(host, &installed))?;
        Ok(installed.is_ok())
    }

    /// Recomputes the hostnames' records from every address now known, preferring a provider's
    /// listing over a host's response to the declaration it was sent, and that over its status.
    /// Asks each zone's provider for its plan of them and writes each plan to `out`. On success
    /// the plan's records are replaced and none remain pending. If the files reject the records
    /// or a provider returns no plan, writes the reason and leaves the plan unchanged. Returns
    /// whether the records were planned again.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn records(&mut self, out: &mut (dyn Write + Send)) -> Result<bool> {
        writeln!(out, "{}", Line::status("Planning", "DNS records"))?;
        let providers = self.providers;
        let machines = self.plan.machines.iter().map(|planned| &planned.asked);
        let (listed, _) = providers.listed(machines).await;
        let addresses = plan::addresses(&self.stating.held, &self.answered, &listed);
        let addressed = match self.stating.manifest.records(&addresses, &BTreeSet::new()) {
            Ok(addressed) => addressed,
            Err(error) => {
                let line = Line::error(format!("failed to configure DNS records: {error}"));
                writeln!(out, "{line}")?;
                return Ok(false);
            }
        };
        let records = providers
            .plan(addressed.records.into_iter().collect())
            .await;
        for line in records.iter().flat_map(plan::planned) {
            writeln!(out, "{line}")?;
        }
        if records.iter().any(|planned| planned.plan.is_err()) {
            return Ok(false);
        }
        self.plan.records = records;
        self.plan.pending.clear();
        Ok(true)
    }

    /// Asks the provider of `asked`, an account that was waiting for its host, for its plan of
    /// the machines configured for it, and writes the plan to `out`. If the plan performs only
    /// what was consented to, it is added to the plan's machines. Otherwise writes the reason and
    /// leaves the plan unchanged. Returns whether it was planned.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn machines(
        &mut self,
        asked: &manifest::Account,
        out: &mut (dyn Write + Send),
    ) -> Result<bool> {
        writeln!(
            out,
            "{}",
            Line::status("Planning", format!("machines in {asked}"))
        )?;
        let awaiting = (self.plan.awaiting.iter())
            .position(|awaiting| awaiting.asked == *asked)
            .expect("a step's account awaits its host");
        let stated = self.plan.awaiting[awaiting].stated.clone();
        let planned = self.providers.plan(vec![(asked.clone(), stated)]).await;
        let planned = planned
            .into_iter()
            .next()
            .expect("a plan of each account asked");
        for line in plan::planned(&planned) {
            writeln!(out, "{line}")?;
        }
        let Ok(changes) = &planned.plan else {
            return Ok(false);
        };
        if let Err(late) = plan::consented(&planned.stated, changes) {
            let line = Line::error(format!("failed to plan machines in {asked}: {late}"));
            writeln!(out, "{line}")?;
            return Ok(false);
        }
        self.plan.awaiting.remove(awaiting);
        self.plan.machines.push(planned);
        Ok(true)
    }

    /// Signs the plan's declaration with the locket's key and declares it to the operator's
    /// kernel, unpublished. It succeeds the running declaration and becomes the declaration the
    /// hosts are moved to.
    ///
    /// # Errors
    ///
    /// Returns the kernel's error if it rejects the declaration.
    fn sign(&mut self) -> Result<()> {
        let logged = self
            .running
            .as_ref()
            .and_then(|running| running.logged.clone());
        let declaration = &self.plan.declaration;
        let signed = Signed::sign(declaration, &self.operator.seed());
        self.kernel
            .declare(signed.clone())
            .map_err(|error| anyhow!(error).context("kernel rejected the declaration"))?;
        self.running = Some(Running {
            signed,
            declaration: declaration.clone(),
            logged,
            published: false,
        });
        Ok(())
    }

    /// Sends `host` the declaration the hosts are moved to, within [`QUIET`] if the plan creates
    /// its machine, otherwise [`HANDED`], and stores the addresses in its response.
    async fn hand(&mut self, host: &Name) {
        let within = if self.plan.makes().contains_key(host) {
            QUIET
        } else {
            HANDED
        };
        let hosts = std::slice::from_ref(host);
        let signed = &self.current().signed;
        let answered = operator::hand(self.kernel, hosts, signed, |_| within).await;
        self.answered.extend(answered);
    }

    /// Copies to `builder`, from this machine's store, the derivations it builds for the
    /// declaration the hosts are moved to that are missing from its store. Writes a line if the
    /// copy fails. Returns whether it succeeded.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn copy(&self, builder: &Name, out: &mut (dyn Write + Send)) -> Result<bool> {
        let declaration = &self.current().declaration;
        let derivations: BTreeSet<StorePath> = declaration
            .builds(builder)
            .map(|built| built.derivation.path.clone())
            .collect();
        let nix = self.operator.machine().nix();
        if let Err(error) = copy_to(self.kernel, nix, declaration, builder, &derivations).await {
            let text = format!("failed to copy derivations to {builder}: {error:#}");
            writeln!(out, "{}", Line::error(text))?;
            return Ok(false);
        }
        Ok(true)
    }
}

/// Applies each change of each of `plans` through `providers`, writing each outcome to `out`.
/// Returns whether every change was applied.
///
/// # Errors
///
/// Returns the error of `out`.
async fn applied<S: Stated>(
    providers: Providers<'_>,
    plans: &[Planned<S>],
    out: &mut (dyn Write + Send),
) -> Result<bool> {
    let mut all = true;
    for planned in plans {
        for change in planned.plan.as_deref().unwrap_or_default() {
            all &= providers.apply(planned, change, Vec::new, out).await?;
        }
    }
    Ok(all)
}

/// Returns whether a deploy signs the plan's declaration: it differs from the running one, or the
/// log records a rejected attempt at the running one.
fn signs(plan: &Plan, observed: &Observed) -> bool {
    plan.declares() || observed.rejected
}

/// Returns the hosts of `declaration` that have not reported in `kept` a stored serial that the
/// declaration does not supersede.
fn behind<'d>(
    declaration: &'d Declaration,
    kept: &'d BTreeMap<Name, Option<u64>>,
) -> impl Iterator<Item = Name> + 'd {
    let current = |host: &Name| !declaration.supersedes(kept.get(host).copied().flatten());
    let hosts = declaration.hosts.keys();
    hosts.filter(move |host| !current(host)).cloned()
}

/// Returns the order in which `hosts` are sent the declaration: by name, except that a host whose
/// machine an account in `awaiting` plans follows that account's host, which must have the
/// declaration before its provider can plan.
fn hand_order(hosts: &BTreeSet<Name>, awaiting: &[Awaiting]) -> Vec<Name> {
    let provider = |host: &Name| {
        let planning = (awaiting.iter())
            .find(|awaiting| (awaiting.stated.iter()).any(|machine| machine.host == host.as_str()));
        planning
            .map(|awaiting| &awaiting.host)
            .filter(|provider| hosts.contains(*provider))
    };
    let mut order: Vec<Name> = Vec::new();
    let mut deferred: Vec<&Name> = Vec::new();
    for host in hosts {
        if provider(host).is_some_and(|provider| !order.contains(provider)) {
            deferred.push(host);
            continue;
        }
        order.push(host.clone());
        let (ready, waiting): (Vec<&Name>, Vec<&Name>) = deferred
            .into_iter()
            .partition(|guest| provider(guest) == Some(host));
        order.extend(ready.into_iter().cloned());
        deferred = waiting;
    }
    order.extend(deferred.into_iter().cloned());
    order
}

/// Returns each host's credential for `locket`, derived from the root key `root`, on the
/// locket's relay.
fn credentials(
    root: &Seed<Root>,
    locket: &manifest::Locket,
) -> BTreeMap<Name, Credential<identity::Host>> {
    let credential = |host: &Name| {
        let names = Names {
            locket: locket.name.clone(),
            host: host.clone(),
        };
        Credential::new(root, names, locket.relay.clone())
    };
    let hosts = locket.hosts.keys();
    hosts.map(|host| (host.clone(), credential(host))).collect()
}

/// Publishes the declaration of `current` to the log, conditional on the log's state when it was
/// read, or on its current state if it did not respond then ([`operator::after`]). A declaration
/// already in the log is not published again. If the log has changed since it was read, it is
/// read again, because an append may have succeeded and its response been lost.
///
/// # Errors
///
/// Returns [`Refusal::Superseded`] if another declaration was published after it,
/// [`Refusal::Unreachable`] if the log does not respond, and the errors of the log.
async fn publish(operator: &Operator<'_>, kernel: &Kernel, current: &Running) -> Result<()> {
    let read = || async { operator::logged(kernel).await.map_err(Refusal::Unreachable) };
    let mut logged = match &current.logged {
        Some(logged) => logged.clone(),
        None => read().await?,
    };
    let log = kernel.log();
    loop {
        let Some(when) = operator::after(&operator.seed().id(), current, &logged)? else {
            return Ok(());
        };
        let put = Put {
            topic: Signed::TOPIC,
            key: String::new(),
            value: Some(schema::encode(&current.signed)),
            when: Some(when),
        };
        match retried(|| log.append(vec![put.clone()])).await {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(_)) => logged = read().await?,
            Err(error) if error.is_transient() => return Err(Refusal::Unreachable(error).into()),
            Err(error) => {
                return Err(anyhow!(error).context("failed to publish the declaration"));
            }
        }
    }
}

/// Copies to `builder` of `declaration` the part of the closure of `derivations` missing from
/// its store. While the builder responds `retry`, asks again for the missing paths and sends
/// them again with [`BACKOFF`], until [`ASK`] has passed.
///
/// # Errors
///
/// Returns nix's error, the request's error, or an error if no component of `builder` exports
/// `locket:nix/copy`.
async fn copy_to(
    kernel: &Kernel,
    nix: Nix<'_>,
    declaration: &Declaration,
    builder: &Name,
    derivations: &BTreeSet<StorePath>,
) -> Result<()> {
    let store = (declaration.components.iter())
        .find(|(_, component)| {
            component.runs_on(builder)
                && component.world.exports.iter().any(|export| export == COPY)
        })
        .map(|(name, _)| name.clone())
        .with_context(|| format!("no component of `{builder}` exports `{COPY}`"))?;
    let derivations: Vec<StorePath> = derivations.iter().cloned().collect();
    let requisites = nix.requisites(&derivations).await?;
    let sender = Name::from_static(native::KERNEL);
    let deadline = Instant::now() + ASK;
    let import = || async {
        let request = Missing {
            paths: requisites.clone(),
        };
        let missing = ask(kernel, Some(builder), &store, &request, ASK).await?;
        if missing.is_empty() {
            return Ok(());
        }
        let message = Message {
            value: Import,
            streams: vec![nix.export(&missing)?],
        };
        kernel
            .request::<Import>(&sender, Some(builder), &store, message)
            .await?;
        anyhow::Ok(())
    };
    import
        .retry(BACKOFF)
        .when(|error: &anyhow::Error| {
            let retry = error.downcast_ref::<schema::Error>();
            retry.is_some_and(schema::Error::is_transient) && Instant::now() < deadline
        })
        .await
}

/// Builds the image of `platform` declared by the locket's flake in `directory`, with nix on
/// `machine`, and returns its file. If the build fails, writes a line and returns `None`.
///
/// # Errors
///
/// Returns the error of `out`.
async fn image(
    machine: &Machine,
    directory: &Path,
    platform: Platform,
    out: &mut (dyn Write + Send),
) -> Result<Option<PathBuf>> {
    let realised = async {
        let output = machine.nix().image(directory, platform).await?.to_string();
        let output = under(&machine.root, Path::new(&output));
        anyhow::Ok(output.join(format!("base-{platform}.raw.zst")))
    };
    match realised.await {
        Ok(file) => Ok(Some(file)),
        Err(error) => {
            let text = format!("failed to build image for {platform}: {error:#}");
            writeln!(out, "{}", Line::error(text))?;
            Ok(None)
        }
    }
}

/// Returns a stream of the bytes of the file `image`, which is opened on the first read, or an
/// empty stream if `image` is `None`.
fn read(image: Option<&Path>) -> BoxStream<'static, schema::Result<Bytes>> {
    let Some(image) = image else {
        return stream::empty().boxed();
    };
    let file = stream::once(tokio::fs::File::open(image.to_owned()));
    let content = file.map_ok(ReaderStream::new).try_flatten();
    let content = content.map_err(|error| schema::Error::Retry(error.to_string()));
    content.boxed()
}

/// Returns the absolute path `path` resolved under `root`.
fn under(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::net::IpAddr;

    use manifest::{Account, At};
    use schema::Name;
    use schema::declaration::{Declaration, Signed};
    use schema::kernel::Status;
    use schema::provider::{Change, Resource, machine};
    use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET};

    use super::{Observed, behind, hand_order, signs};
    use crate::operator::Running;
    use crate::plan::{self, Awaiting, Late, Plan, consented};

    /// The plan of the canonical declaration at `serial`, replacing `running`, with no account
    /// changes.
    fn plan(running: Option<&Declaration>, serial: u64) -> Plan {
        Plan {
            notes: Vec::new(),
            running: running.cloned(),
            declaration: Declaration {
                serial,
                ..schema::test::declaration()
            },
            machines: Vec::new(),
            awaiting: Vec::new(),
            buckets: Vec::new(),
            unaccessed: Vec::new(),
            records: Vec::new(),
            accounts: Vec::new(),
            unlisted: Vec::new(),
            pending: Vec::new(),
            bring_in: None,
        }
    }

    /// The state a deploy observes if the canonical declaration is running and published at
    /// serial 1, and every host has it stored.
    fn observed() -> Observed {
        let declaration = schema::test::declaration();
        let signed = Signed::sign(&declaration, &schema::test::root(0).child(&LOCKET));
        let serials = declaration.hosts.keys().map(|host| (host.clone(), Some(1)));
        Observed {
            serials: serials.collect(),
            running: Some(Running {
                signed,
                declaration,
                logged: None,
                published: true,
            }),
            statuses: BTreeMap::new(),
            rejected: false,
        }
    }

    /// The machine of `host`, as declared to a provider.
    fn guest(host: &Name) -> machine::Machine {
        machine::Machine {
            host: host.to_string(),
            platform: machine::Platform::Aarch64Linux,
            settings: String::new(),
            credential: Vec::new(),
            ports: machine::Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        }
    }

    /// The change that creates the machine of `host`.
    fn create(host: &Name) -> Change {
        Change::Create(Resource {
            kind: machine::KIND.to_owned(),
            name: host.to_string(),
            state: String::new(),
        })
    }

    #[test]
    fn a_declaration_is_signed_where_it_changed_or_an_attempt_was_rejected() {
        let current = observed();
        let running = (current.running.as_ref()).map(|running| &running.declaration);
        let rejected = Observed {
            rejected: true,
            ..observed()
        };
        let signed = [
            signs(&plan(running, 2), &current),
            signs(&plan(None, 2), &current),
            signs(&plan(running, 2), &rejected),
        ];
        assert_eq!(signed, [false, true, true]);
    }

    #[test]
    fn a_host_is_behind_until_it_stores_a_declaration_not_superseded() {
        let declaration = Declaration {
            serial: 2,
            ..schema::test::declaration()
        };
        let kept = BTreeMap::from([(CLOUD, Some(2)), (GUEST, Some(1)), (LAPTOP, None)]);
        let behind: Vec<Name> = behind(&declaration, &kept).collect();
        assert_eq!(behind, [GUEST, LAPTOP]);
    }

    #[test]
    fn a_guest_is_handed_after_the_mac_that_plans_its_machine() {
        let awaiting = Awaiting {
            asked: Account {
                vendor: Name::from_static("hypervisor"),
                name: LAPTOP.to_string(),
                at: At::Host(LAPTOP),
            },
            host: LAPTOP,
            stated: vec![guest(&GUEST)],
        };
        let hosts = BTreeSet::from([CLOUD, GUEST, LAPTOP]);
        assert_eq!(hand_order(&hosts, &[]), [CLOUD, GUEST, LAPTOP]);
        assert_eq!(hand_order(&hosts, &[awaiting]), [CLOUD, LAPTOP, GUEST]);
    }

    #[test]
    fn a_late_plan_makes_only_the_machines_consented_to() {
        let stated = [guest(&GUEST)];
        let made = create(&GUEST);
        let other = create(&CLOUD);
        let changed = Change::Delete(Resource {
            kind: machine::KIND.to_owned(),
            name: GUEST.to_string(),
            state: String::new(),
        });
        let answers = [
            consented(&stated, &[]),
            consented(&stated, std::slice::from_ref(&made)),
            consented(&stated, &[made.clone(), other.clone()]),
            consented(&stated, std::slice::from_ref(&changed)),
        ];
        let expected = [
            Ok(()),
            Ok(()),
            Err(Late::Unconsented(vec![other])),
            Err(Late::Unconsented(vec![changed])),
        ];
        assert_eq!(answers, expected);
    }

    #[test]
    fn a_hosts_addresses_are_its_providers_listing_over_its_hands_answer_over_its_status() {
        let declaration = schema::test::declaration();
        let status = |host: &Name, address: &str| -> (Name, Status) {
            let address: IpAddr = address.parse().expect("an address");
            let status = Status {
                addresses: BTreeSet::from([address]),
                ..schema::test::status(&declaration, host)
            };
            (host.clone(), status)
        };
        let observed = Observed {
            running: None,
            serials: BTreeMap::new(),
            statuses: BTreeMap::from([
                status(&CLOUD, "203.0.113.7"),
                status(&GUEST, "2001:db8::2"),
                status(&LAPTOP, "198.51.100.3"),
            ]),
            rejected: false,
        };
        let answered = BTreeMap::from([
            (CLOUD, vec!["203.0.113.8".to_owned()]),
            (GUEST, vec!["2001:db8::3".to_owned()]),
        ]);
        let listed = BTreeMap::from([(CLOUD, vec!["203.0.113.9".to_owned()])]);
        let expected = BTreeMap::from([
            (CLOUD, vec!["203.0.113.9".to_owned()]),
            (GUEST, vec!["2001:db8::3".to_owned()]),
            (LAPTOP, vec!["198.51.100.3".to_owned()]),
        ]);
        let addresses = plan::addresses(&observed.addresses(), &answered, &listed);
        assert_eq!(addresses, expected);
    }
}
