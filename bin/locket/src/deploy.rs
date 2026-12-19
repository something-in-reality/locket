//! The deploy: computes one declaration from the locket's files, shows the plan, and applies it
//! if the person consents.
//!
//! [`deploy()`] reads state, decides, then acts:
//!
//! 1. [`Prepared::read`]: nix evaluates the files once
//!    ([`Nix::evaluate`](crate::nix::Nix::evaluate)), and each app's flake. The declaration is
//!    computed from them, the release, and the keys derived from the root key. Each host's system
//!    and each app is a store path with the derivation that builds it, so nothing needs to be
//!    built to compute the declaration. An error here changes nothing, because the operator's
//!    kernel has not started.
//! 2. [`Observed::read`]: the operator's kernel finds the running declaration from the hosts and
//!    the database ([`Operator::running`]). It also reads each host's status, which shows the
//!    addresses of hosts that no provider lists, and whether an attempt at the running
//!    declaration's serial was rejected. The new declaration gets the serial after the running one.
//! 3. [`Plan::ask`]: each provider is asked for its plan, except a zone with a name whose edge's
//!    addresses are not yet known; that zone is asked after the hosts receive the declaration.
//!    The [`Plan`] is shown.
//! 4. [`Deploy::run`]: applies the plan in a fixed sequence, unless the command is `diff` or a
//!    provider returned no plan. An action that fails stops only the actions that need it, and
//!    the deploy then ends failed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use bytes::Bytes;
use futures::stream::{self, BoxStream, StreamExt as _, TryStreamExt as _};
use identity::{Root, Seed};
use kernel::{Kernel, Message};
use manifest::{Flake, Manifest, Printed};
use schema::database::{Database as _, Put};
use schema::declaration::{Component, Declaration, Envelope, Platform};
use schema::interface::nix::COPY;
use schema::kernel::Status;
use schema::nix::{Add, Missing, StorePath};
use schema::provider::{Change, Resources, machine};
use schema::{Event as _, Name, Transient as _, native};
use tokio::time::Instant;
use tokio_util::io::ReaderStream;

use crate::files::Directory;
use crate::line::{Line, elapsed};
use crate::nix::Nix;
use crate::operator::{self, ASK, HANDED, REACH, reached, retried, send};
use crate::operator::{Local, Running, Signed};
use crate::plan::{self, Late, Plan, Planned, Providers};
use crate::watch::{self, QUIET, Tables};
use crate::{Address, Exit, Machine, Operator, Within, key};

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
    /// The database does not respond, and no other source shows what is running, or a declaration
    /// is being published.
    #[error("the database is unreachable")]
    Unreachable(#[source] database::Error),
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
/// to `out` and asks for confirmation at `machine`'s terminal. A deploy, but not `diff`, takes
/// the lock on the locket's state ([`Operator::lock`]) before it reads the state.
///
/// # Errors
///
/// Returns a [`Refusal`] before anything outside the locket changes, such as
/// [`Refusal::Locked`] if another deploy has the lock, and the errors of the key, the files, the
/// kernel, the database and `out`.
pub(crate) async fn deploy(
    machine: &Machine,
    within: &Within,
    locket: Option<&Name>,
    consent: Consent,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let started = Instant::now();
    let root = key::read(machine)?;
    let prepared = Prepared::read(&root, within, locket, machine).await?;
    let operator = Operator::new(&root, Address::from(&prepared.directory.locket), machine);
    let _locked = (consent != Consent::Diff)
        .then(|| operator.lock())
        .transpose()?;
    let local = operator.kernel(prepared.command.clone()).await?;
    let observed = Observed::read(&operator, &local).await?;
    let accounts = manifest::accounts(&prepared.directory.locket);
    let providers = Providers {
        kernel: &local.kernel,
        command: &prepared.command,
        accounts: &accounts,
    };
    let plan = Plan::ask(providers, &root, &observed, &prepared)
        .await
        .map_err(Refusal::Manifest)?;
    write!(out, "{plan}")?;
    if observed.rejected && !plan.declares() {
        let text = format!(
            "serial {} was rejected; signing the declaration again as serial {}",
            plan.declaration.serial - 1,
            plan.declaration.serial,
        );
        writeln!(out, "{}", Line::note(text))?;
    }
    let mut deploy = Deploy {
        local: &local,
        operator: &operator,
        plan,
        observed: &observed,
        prepared: &prepared,
        providers,
        running: observed.running.clone(),
        directory: &prepared.directory.path,
        images: BTreeMap::new(),
        answered: BTreeMap::new(),
    };
    let exit = if deploy.plan.failed() {
        Exit::Failed
    } else if consent == Consent::Diff {
        Exit::Converged
    } else {
        deploy.run(consent, out).await?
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
/// evaluated by nix, the release, the components of the operator's kernel, and the declaration
/// without a serial.
#[derive(Debug)]
pub(crate) struct Prepared {
    directory: Directory,
    printed: Printed,
    apps: BTreeMap<Name, Flake>,
    release: BTreeMap<Name, manifest::Definition>,
    command: BTreeMap<Name, Component>,
    pub(crate) declared: manifest::Declared,
}

impl Prepared {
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
    ) -> Result<Prepared> {
        let path = &within.files()?;
        let nix = machine.nix();
        let printed = nix.evaluate(path).await.map_err(Refusal::Nix)?;
        let directory = Directory::read(path, printed.lockets.clone(), locket)?;
        let mut apps = BTreeMap::new();
        for (name, platform) in manifest::apps(&directory.locket).map_err(Refusal::Manifest)? {
            let app = (nix.app(&printed, &directory.locket.name, &name, platform))
                .map_err(Refusal::Nix)?;
            apps.insert(name, app);
        }
        let release = machine.release.clone()?.definitions()?;
        let tokens = directory.tokens(root)?;
        let command =
            manifest::command(&directory.locket, &release, &tokens).map_err(Refusal::Manifest)?;
        let stated = Manifest::new(
            &directory.files,
            &directory.locket,
            &release,
            &printed,
            &apps,
        );
        let (secrets, _) = stated.secrets().map_err(Refusal::Manifest)?;
        let opened = (secrets.iter())
            .map(|secret| Ok((secret.file.clone(), directory.open(root, &secret.file)?)))
            .collect::<Result<_>>()?;
        let declared = stated.declare(root, &opened).map_err(Refusal::Manifest)?;
        Ok(Prepared {
            directory,
            printed,
            apps,
            release,
            command,
            declared,
        })
    }

    /// Returns the manifest of the files.
    pub(crate) fn manifest(&self) -> Manifest<'_> {
        let files = &self.directory.files;
        Manifest::new(
            files,
            &self.directory.locket,
            &self.release,
            &self.printed,
            &self.apps,
        )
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
    /// Each host's latest status in the database.
    pub(crate) statuses: BTreeMap<Name, Status>,
    /// Whether the database records a rejected attempt at the running declaration's serial: a build
    /// of a store path that a host has, or a host's switch.
    pub(crate) rejected: bool,
}

impl Observed {
    /// Reads the state through `operator`'s kernel `local`: the hosts and the database, and, if a
    /// declaration is running and the database responded, each status and rejected attempt in the
    /// database. Before the locket's first deploy the database has nothing to read.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Operator::running`], and [`Refusal::Unreachable`] if the database
    /// does not respond.
    async fn read(operator: &Operator<'_>, local: &Local) -> Result<Observed> {
        let (running, serials) = operator.running(local).await?;
        let logged = running.as_ref().filter(|running| running.logged.is_some());
        let (statuses, rejected) = match logged {
            Some(running) => {
                let tables = reached(Tables::read(&local.database()))
                    .await
                    .map_err(Refusal::Unreachable)?;
                (tables.statuses(), tables.rejected(&running.declaration))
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
    pub(crate) fn declaration(&self) -> Option<&Declaration> {
        self.running.as_ref().map(|running| &running.declaration)
    }

    /// Returns each host's addresses from its kernel's status.
    pub(crate) fn addresses(&self) -> BTreeMap<Name, Vec<String>> {
        let held = self.statuses.iter().map(|(host, status)| {
            let addresses = status.addresses.iter().map(ToString::to_string);
            (host.clone(), addresses.collect())
        });
        held.collect()
    }
}

/// The state the actions of a deploy act on, and the results they record as they run.
struct Deploy<'a> {
    /// The operator's kernel and its database.
    local: &'a Local,
    /// The operator.
    operator: &'a Operator<'a>,
    /// The plan shown, with its records as last planned again, and each late plan.
    plan: Plan,
    /// The state the plan was computed from.
    observed: &'a Observed,
    /// The files the plan was computed from.
    prepared: &'a Prepared,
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
    /// Applies the plan, given the `observed` state and the person's `consent`, in one line: asks
    /// the person; creates the planned machines and applies the buckets', the records' and the
    /// accounts' changes; signs the declaration and, where the database answered, reserves its
    /// serial by publishing it; sends it to each host that is behind; plans each late zone once,
    /// with the addresses now known, and applies what it was consented; copies to each builder;
    /// publishes a declaration not yet published; sends the declaration again to each guest that
    /// did not accept it, which its Mac creates when it switches to the declaration; and follows
    /// the hosts. A host whose machine was not created is not sent the declaration. A publish
    /// after the hosts, and each guest's second sending, wait for every copy: if a copy fails,
    /// only the hosts that accepted the declaration are followed, and each guest that did not is
    /// counted as failed. Returns [`Exit::Failed`] if an action failed or did not run, and
    /// otherwise how following the hosts ended.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Cancelled`] and [`Refusal::Unasked`] if the person does not consent,
    /// [`Refusal::Superseded`] if another deploy published first, and the errors of the
    /// kernel, the database and `out`.
    async fn run(&mut self, consent: Consent, out: &mut (dyn Write + Send)) -> Result<Exit> {
        let observed = self.observed;
        let signs = signs(&self.plan, observed);
        if consent == Consent::Ask && (self.plan.changes() || observed.rejected) {
            self.ask().await?;
        }
        let mut lost = BTreeSet::new();
        let machines = self.plan.machines.clone();
        let mut failed = !self.create(&machines, &mut lost, out).await?;
        failed |= !applied(self.providers, &self.plan.buckets, out).await?;
        failed |= !applied(self.providers, &self.plan.records, out).await?;
        failed |= !applied(self.providers, &self.plan.accounts, out).await?;
        if signs {
            let serial = self.plan.declaration.serial;
            let line = Line::status("Signing", format!("declaration (serial {serial})"));
            writeln!(out, "{line}")?;
            self.sign()?;
        }
        let published = (observed.running.as_ref()).is_some_and(|running| running.published);
        let reserved = signs && self.current().logged.is_some();
        if reserved {
            self.publish(out).await?;
        }
        let declaration = self.current().declaration.clone();
        let held = observed.addresses();
        let unaddressed = (declaration.hosts.keys())
            .filter(|host| held.get(*host).is_none_or(Vec::is_empty))
            .cloned();
        let hosts: BTreeSet<Name> = behind(&declaration, &observed.serials)
            .chain(unaddressed)
            .collect();
        let made: BTreeSet<Name> = self.plan.makes().into_keys().collect();
        let within = |host: &Name| if made.contains(host) { QUIET } else { HANDED };
        let unanswered = self.hand(&hosts, &lost, within, out).await?;
        let (guests, refused): (BTreeSet<Name>, BTreeSet<Name>) = unanswered
            .into_iter()
            .partition(|host| self.mac(host).is_some());
        self.refused(&refused, out)?;
        for late in self.plan.late_records.clone() {
            failed |= !self.records(&late, out).await?;
        }
        let builders = (declaration.builders.iter())
            .map(|builder| &builder.host)
            .filter(|builder| declaration.builds(builder).next().is_some());
        let mut copied = true;
        for builder in builders {
            if lost.contains(builder) {
                copied = false;
                continue;
            }
            let line = Line::status("Copying", format!("derivations to {builder}"));
            writeln!(out, "{line}")?;
            copied &= self.copy(builder, out).await?;
        }
        let unmade = if copied {
            if !reserved && (signs || !published) {
                self.publish(out).await?;
            }
            let unmade = self.hand(&guests, &lost, |_| QUIET, out).await?;
            self.refused(&unmade, out)?;
            unmade
        } else {
            failed = true;
            guests
        };
        let unmade: BTreeSet<Name> = unmade.into_iter().chain(lost).collect();
        let followed = watch::follow(self.local, &declaration, &unmade, out).await?;
        Ok(if failed { Exit::Failed } else { followed })
    }

    /// Publishes the declaration the hosts are moved to ([`publish`]), and writes that it does to
    /// `out`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`publish`] and of `out`.
    async fn publish(&self, out: &mut (dyn Write + Send)) -> Result<()> {
        let serial = self.current().declaration.serial;
        let line = Line::status("Publishing", format!("declaration (serial {serial})"));
        writeln!(out, "{line}")?;
        publish(self.operator, self.local, self.current()).await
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

    /// Builds the image of each platform that a change of `machines` creates a NixOS host from,
    /// then has each change applied: a change that creates a NixOS host with the host's
    /// credential and, as the request's stream, its platform's image; any other with neither.
    /// Adds to `lost` each host whose machine was not created. Writes each outcome to `out`.
    /// Returns whether every image was built and every change applied.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn create(
        &mut self,
        machines: &[Planned<Vec<machine::Machine>>],
        lost: &mut BTreeSet<Name>,
        out: &mut (dyn Write + Send),
    ) -> Result<bool> {
        let changes = machines.iter().flat_map(|planned| {
            let changes = planned.plan.as_deref().unwrap_or_default();
            changes.iter().map(move |change| (planned, change))
        });
        let platforms: BTreeSet<Platform> = (changes.clone())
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
        let credentials = &self.prepared.declared.credentials;
        for (planned, change) in changes {
            let made = plan::made(change);
            let credential = made.as_ref().and_then(|host| credentials.get(host));
            let (provision, image) = match (self.plan.image(change), credential) {
                (Some(platform), Some(credential)) => match &self.images[&platform] {
                    Some(image) => {
                        let credential = credential.to_vec();
                        (Some(machine::Provision { credential }), Some(image.clone()))
                    }
                    None => {
                        all = false;
                        lost.extend(made);
                        continue;
                    }
                },
                _ => (None, None),
            };
            let streams = || image.iter().map(|image| read(image)).collect();
            if !(self.providers)
                .apply(planned, change, provision, streams, out)
                .await?
            {
                all = false;
                lost.extend(made);
            }
        }
        Ok(all)
    }

    /// Asks the provider of `late` for its plan of `stated`, once, and writes the plan to `out`.
    /// Returns the plan with only the changes the person consented to, and whether the provider
    /// returned a plan that changes nothing else. A refused change is written with the deploy to
    /// run again.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn late<S: Resources>(
        &self,
        late: &Late,
        stated: S,
        out: &mut (dyn Write + Send),
    ) -> Result<(Planned<S>, bool)> {
        let asked = &late.asked;
        writeln!(out, "{}", Line::status("Planning", asked.to_string()))?;
        let planned = self.providers.plan(vec![(asked.clone(), stated)]).await;
        let mut planned = planned
            .into_iter()
            .next()
            .expect("a plan of the account asked");
        for line in plan::planned(&planned) {
            writeln!(out, "{line}")?;
        }
        let Ok(changes) = &mut planned.plan else {
            return Ok((planned, false));
        };
        let refused: Vec<Change> = late.unconsented(changes).into_iter().cloned().collect();
        changes.retain(|change| !refused.contains(change));
        for change in &refused {
            let resource = change.resource();
            let text = format!(
                "refused to change {} {} in {asked}: the change was not approved",
                resource.kind, resource.name
            );
            writeln!(out, "{}", Line::error(text))?;
        }
        if !refused.is_empty() {
            writeln!(out, "{}", Line::help("run `locket deploy` again"))?;
        }
        Ok((planned, refused.is_empty()))
    }

    /// Computes the records of the late zone `late` from every address now known, preferring a
    /// provider's listing over a host's response to the declaration it was sent, and that over
    /// its status, and applies the zone's [`late`](Deploy::late) plan. Returns whether every
    /// change was applied.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn records(&self, late: &Late, out: &mut (dyn Write + Send)) -> Result<bool> {
        let machines = self.plan.machines.iter().map(|planned| &planned.asked);
        let (listed, _) = self.providers.listed(machines).await;
        let held = self.observed.addresses();
        let addresses = plan::addresses(&held, &self.answered, &listed);
        let addressed = match self
            .prepared
            .manifest()
            .records(&addresses, &BTreeSet::new())
        {
            Ok(addressed) => addressed,
            Err(error) => {
                let line = Line::error(format!("failed to configure DNS records: {error}"));
                writeln!(out, "{line}")?;
                return Ok(false);
            }
        };
        let stated = addressed.records.get(&late.asked).cloned();
        let (planned, consented) = self.late(late, stated.unwrap_or_default(), out).await?;
        Ok(applied(self.providers, &[planned], out).await? && consented)
    }

    /// Returns the declaration the hosts are moved to.
    fn current(&self) -> &Running {
        self.running
            .as_ref()
            .expect("a declaration runs, or is signed before a step that brings the hosts to it")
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
        (self.local.kernel)
            .declare(signed.envelope.clone(), signed.body.clone())
            .map_err(|error| anyhow!(error).context("kernel rejected the declaration"))?;
        self.running = Some(Running {
            signed,
            declaration: declaration.clone(),
            logged,
            published: false,
        });
        Ok(())
    }

    /// Sends the declaration the hosts are moved to to each of `hosts` but those in `lost`, at
    /// once, giving each the time `within` returns for it, and stores the addresses in each
    /// response. Returns the hosts that did not accept it.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn hand(
        &mut self,
        hosts: &BTreeSet<Name>,
        lost: &BTreeSet<Name>,
        within: impl Fn(&Name) -> Duration,
        out: &mut (dyn Write + Send),
    ) -> Result<BTreeSet<Name>> {
        let hosts: Vec<Name> = hosts.difference(lost).cloned().collect();
        for host in &hosts {
            let line = Line::status("Sending", format!("declaration to {host}"));
            writeln!(out, "{line}")?;
        }
        let signed = &self.current().signed;
        let answered = operator::hand(&self.local.kernel, &hosts, signed, within).await;
        let unanswered = hosts
            .into_iter()
            .filter(|host| !answered.contains_key(host));
        let unanswered = unanswered.collect();
        self.answered.extend(answered);
        Ok(unanswered)
    }

    /// Writes a warning for each of `hosts`, which did not accept the declaration, with how a
    /// person installs a host that no provider creates, or which Mac makes a guest; each may
    /// still read the declaration once it is published.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    fn refused(&self, hosts: &BTreeSet<Name>, out: &mut (dyn Write + Send)) -> Result<()> {
        let declaration = &self.current().declaration;
        for host in hosts {
            let line = Line::warning(format!("{host} did not accept the declaration"));
            writeln!(out, "{line}")?;
            let installed =
                (declaration.hosts.get(host)).is_some_and(|host| host.machine.is_none());
            let help = match self.mac(host) {
                Some(mac) => Some(format!(
                    "{host} is a guest of {mac}, made when {mac} switches"
                )),
                None if installed => Some(format!(
                    "a person installs {host}: see `locket key credential {host}`"
                )),
                None => None,
            };
            if let Some(help) = help {
                writeln!(out, "{}", Line::help(help))?;
            }
        }
        Ok(())
    }

    /// Returns the Mac whose guest `host` is, or `None` for a host that is no guest.
    fn mac(&self, host: &Name) -> Option<&Name> {
        let configured = self.prepared.directory.locket.hosts.get(host)?;
        configured.guest.as_ref().map(|guest| &guest.host)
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
        let secret = manifest::copier(&self.operator.seed());
        let copied = copy_to(
            &self.local.kernel,
            nix,
            (declaration, &secret),
            builder,
            &derivations,
        );
        if let Err(error) = copied.await {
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
async fn applied<S: Resources>(
    providers: Providers<'_>,
    plans: &[Planned<S>],
    out: &mut (dyn Write + Send),
) -> Result<bool> {
    let mut all = true;
    for planned in plans {
        for change in planned.plan.as_deref().unwrap_or_default() {
            let provision = S::Provision::default();
            all &= providers
                .apply(planned, change, provision, Vec::new, out)
                .await?;
        }
    }
    Ok(all)
}

/// Returns whether a deploy signs the plan's declaration: it differs from the running one, or the
/// database records a rejected attempt at the running one.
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

/// Publishes the declaration of `current` to the database, conditional on the database's state when it was
/// read, or on its current state if it did not respond then ([`operator::after`]). A declaration
/// already in the database is not published again. If the database has changed since it was read, it is
/// read again, because an append may have succeeded and its response been lost.
///
/// # Errors
///
/// Returns [`Refusal::Superseded`] if another declaration was published after it,
/// [`Refusal::Unreachable`] if the database does not respond, and the errors of the database.
async fn publish(operator: &Operator<'_>, local: &Local, current: &Running) -> Result<()> {
    let read = || async { operator::logged(local).await.map_err(Refusal::Unreachable) };
    let mut logged = match &current.logged {
        Some(logged) => logged.clone(),
        None => read().await?,
    };
    let database = local.database();
    loop {
        let Some(expected) = operator::after(&operator.seed().id(), current, &logged)? else {
            return Ok(());
        };
        let put = || {
            let body = Bytes::from(current.signed.body.clone());
            Put {
                topic: Envelope::TOPIC,
                key: None,
                value: Some(schema::encode(&current.signed.envelope)),
                body: Some(stream::iter([Ok(body)]).boxed()),
                expected: Some(expected),
            }
        };
        match retried(REACH, database::Error::is_transient, || {
            database.append(vec![put()])
        })
        .await
        {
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
/// its store: the narinfo of each path as this machine's store registers it, signed with
/// `secret`, the key the declaration names as its `operator_key`, and its NAR. While
/// the builder responds `retry`, asks again for the missing paths and sends them again,
/// [`retried`] for up to [`ASK`].
///
/// # Errors
///
/// Returns nix's error, the request's error, or an error if no component of `builder` exports
/// `locket:nix/copy`.
async fn copy_to(
    kernel: &Kernel,
    nix: Nix<'_>,
    (declaration, secret): (&Declaration, &[u8; 32]),
    builder: &Name,
    derivations: &BTreeSet<StorePath>,
) -> Result<()> {
    let store = (declaration.components.iter())
        .find(|(_, component)| {
            component.runs_on(builder)
                && (component.instance.world.exports.iter()).any(|export| export == COPY)
        })
        .map(|(name, _)| name.clone())
        .with_context(|| format!("no component of `{builder}` exports `{COPY}`"))?;
    let derivations: Vec<StorePath> = derivations.iter().cloned().collect();
    let requisites = nix.requisites(&derivations).await?;
    let sender = native::KERNEL;
    let add = || async {
        let request = Missing {
            paths: requisites.clone(),
        };
        let message = || Message::from(request.clone());
        let missing = send(kernel, Some(builder), &store, message, ASK).await?;
        if missing.is_empty() {
            return Ok(());
        }
        let mut narinfos = nix.registrations(&missing).await?;
        for narinfo in &mut narinfos {
            narinfo.sign(&declaration.operator_key.name, secret);
        }
        let (mut written, nars) = futures::channel::mpsc::channel(1);
        let message = Message {
            value: Add {
                narinfos: narinfos.iter().map(ToString::to_string).collect(),
            },
            streams: vec![nars.boxed()],
        };
        let added = kernel.request::<Add>(&sender, Some(builder), &store, message);
        let fed = async move {
            for narinfo in &narinfos {
                let mut nar = nix.dump(&narinfo.path)?;
                while let Some(chunk) = nar.next().await {
                    let failed = chunk.is_err();
                    if futures::SinkExt::send(&mut written, chunk).await.is_err() || failed {
                        return anyhow::Ok(());
                    }
                }
            }
            anyhow::Ok(())
        };
        let (added, fed) = tokio::join!(added, fed);
        fed?;
        added?;
        anyhow::Ok(())
    };
    let transient = |error: &anyhow::Error| {
        (error.downcast_ref::<schema::Error>()).is_some_and(schema::Error::is_transient)
    };
    retried(ASK, transient, add).await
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

/// Returns a stream of the bytes of the file `image`, which is opened on the first read. A missing
/// file is a permanent error, and any other error of the read is transient.
fn read(image: &Path) -> BoxStream<'static, schema::Result<Bytes>> {
    let path = image.to_owned();
    let file = stream::once(tokio::fs::File::open(image.to_owned()));
    let content = file.map_ok(ReaderStream::new).try_flatten();
    let content = content.map_err(move |error| {
        let text = format!("failed to read `{}`: {error}", path.display());
        match error.kind() {
            std::io::ErrorKind::NotFound => schema::Error::Reject(text),
            _ => schema::Error::Retry(text),
        }
    });
    content.boxed()
}

/// Returns the absolute path `path` resolved under `root`.
fn under(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::{BTreeMap, BTreeSet};
    use std::net::IpAddr;

    use manifest::Account;
    use schema::Name;
    use schema::declaration::Declaration;
    use schema::kernel::Status;
    use schema::provider::{Change, Resource, Update};
    use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET};

    use super::{Observed, behind, read, signs};
    use crate::operator::{Running, Signed};
    use crate::plan::{self, Late, Plan};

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
            buckets: Vec::new(),
            unaccessed: Vec::new(),
            records: Vec::new(),
            late_records: Vec::new(),
            accounts: Vec::new(),
            unlisted: Vec::new(),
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

    #[tokio::test]
    async fn a_missing_image_is_a_permanent_error() {
        use futures::StreamExt as _;

        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut image = read(&directory.path().join("base.raw.zst"));
        assert_matches!(image.next().await, Some(Err(schema::Error::Reject(_))));
    }

    #[test]
    fn a_late_plan_creates_or_updates_only_what_was_consented() {
        let late = Late {
            asked: Account {
                vendor: Name::from_static("cloudflare"),
                name: "example.org".to_owned(),
                settings: "{}".to_owned(),
            },
            consented: BTreeSet::from(["www.example.org".to_owned()]),
        };
        let record = |name: &str| Resource {
            kind: "record".to_owned(),
            name: name.to_owned(),
            state: Some("192.0.2.1".to_owned()),
        };
        let made = Change::Create(record("www.example.org A"));
        let other = Change::Create(record("mail.example.org A"));
        let updated = Change::Update(Update {
            from: record("www.example.org AAAA"),
            to: record("www.example.org AAAA"),
        });
        let deleted = Change::Delete(record("www.example.org A"));
        let plan = [made, other.clone(), updated, deleted.clone()];
        assert_eq!(late.unconsented(&plan), [&other, &deleted]);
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
