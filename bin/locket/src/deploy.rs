//! The deploy: the locket's files stated as one declaration, shown, and on consent made so.
//!
//! [`deploy()`] observes, decides, then acts:
//!
//! 1. [`Declaring::read`]: nix evaluates the files once
//!    ([`Nix::evaluate`](crate::nix::Nix::evaluate)), and each app's flake; the declaration is
//!    stated from them, the release and what the key derives. Each host's system and each app is
//!    a store path and the derivation that makes it: nothing need be built for it to be stated.
//!    A refusal here changes nothing, as the operator's kernel has not started.
//! 2. [`Observed::read`]: the operator's kernel learns the declaration running from the hosts and
//!    the log, handing it to each host that missed it ([`Operator::running`]); each host's
//!    status: whether this Mac is brought in, and the addresses of a host no provider lists; and
//!    whether an attempt of the running declaration's serial was rejected. The declaration is
//!    stated at the serial after the one running.
//! 3. [`Plan::ask`]: each provider is asked its plan, but a machine provider whose host holds no
//!    declaration, which is asked once the host is handed one. The [`Plan`] is shown.
//! 4. [`step::steps`]: what the deploy does is decided from the plan, what was observed and the
//!    person's consent, each [`Step`] with the steps it needs made before it; `diff` takes none.
//!    [`step::next`] gives the step taken next, and [`Deploy::take`] takes it, writing what a
//!    person reads; the steps are stated again from the plan as the steps taken left it, until
//!    no step is left whose needs were made.
//! 5. [`step::exit`]: how the deploy ends, from what each step made and how following the hosts
//!    ended.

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
use schema::{Event as _, Name, Transient as _, native};
use tokio::time::Instant;
use tokio_util::io::ReaderStream;

use crate::line::{Line, elapsed};
use crate::nix::Nix;
use crate::operator::Running;
use crate::operator::{self, ASK, BACKOFF, HANDED, Opened, ask, reached, retried};
use crate::plan::{self, Plan, Providers, Stating};
use crate::step::{self, Step};
use crate::watch::{self, QUIET};
use crate::{Address, Exit, Machine, Operator, Within, darwin, key};

/// How a person consents to a deploy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Consent {
    /// Shows what would change, and changes nothing: `diff`.
    Diff,
    /// Asks at the terminal before anything changes.
    Ask,
    /// Consents to the changes as shown: `--yes`.
    Yes,
}

/// Why the command refuses.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The files state no declaration.
    #[error(transparent)]
    Manifest(manifest::Error),
    /// Nix does not evaluate the files, or an app's flake.
    #[error("failed to evaluate the locket with nix")]
    Nix(#[source] crate::nix::Error),
    /// The log does not answer where nothing else tells what runs, or a declaration is published.
    #[error("the log is unreachable")]
    Unreachable(#[source] log::Error),
    /// No host keeps a declaration, and the operator's kernel keeps none.
    #[error("no declaration has been published")]
    Undeclared,
    /// The deploy changes something, and standard input is no terminal to ask at.
    #[error("cannot ask for confirmation: standard input is not a terminal")]
    Unasked,
    /// The person did not consent.
    #[error("deploy cancelled")]
    Cancelled,
    /// Another deploy published a declaration after the one this deploy read.
    #[error("another deploy published a newer declaration")]
    Superseded,
    /// This machine is named as a Mac the files state, to be brought in, and is of another
    /// platform.
    #[error("this machine is `{host}`, configured as {stated}, but its system is {machine}")]
    Platform {
        /// The host.
        host: Name,
        /// The host's platform, as the files state it.
        stated: Platform,
        /// Nix's system of this machine.
        machine: String,
    },
    /// This machine is no host of a locket, and `-C` names no locket's files.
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
    /// Another deploy of the locket runs on this machine.
    #[error("another deploy of `{0}` is running on this machine")]
    Locked(Name),
}

impl Refusal {
    /// Returns what the person can do about the refusal, printed after it as `help:`.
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

/// Deploys the locket `locket` of the files `within` finds, or the one they state, under the key
/// of `machine`, from it: states the declaration, shows the plan, and as `consent` allows makes
/// it so and follows every host to it, writing what a person reads to `out` and asking at its
/// terminal.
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
    let unmade =
        (step::steps(&plan, &observed, consent).into_iter()).filter_map(|(step, _)| match step {
            Step::Hand(host) => Some(host),
            _ => None,
        });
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
        unmade: unmade.collect(),
        followed: None,
    };
    let mut made = BTreeMap::new();
    let steps = loop {
        let steps = step::steps(&deploy.plan, &observed, consent);
        let Some(step) = step::next(&steps, &made).cloned() else {
            break steps;
        };
        let done = deploy.take(&step, out).await?;
        made.insert(step, done);
    };
    let exit = step::exit(&steps, &made, &deploy.plan, deploy.followed);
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

/// What the files state, read before the operator's kernel starts: the locket's files as nix
/// evaluated them, the release, the components of the operator's kernel, what the key derives for
/// the hosts, and the declaration at no serial.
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
    /// Returns what the files of the locket `locket` that `within` finds, or the one they state,
    /// state under the key `root`, as `machine` evaluates them.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Nix`] and [`Refusal::Manifest`] where nix or the files refuse, and the
    /// errors of the release and of opening the sealed files.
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

/// What the deploy observes of the locket before it plans: the declaration running, the serial
/// of the one each host that answered keeps, each host's newest status, and whether an attempt
/// of the running declaration's serial was rejected.
#[derive(Debug)]
pub(crate) struct Observed {
    /// The declaration running; `None` before the locket's first deploy.
    pub(crate) running: Option<Running>,
    /// The serial of the declaration each host that answered keeps, or none.
    pub(crate) serials: BTreeMap<Name, Option<u64>>,
    /// Each host's newest status the log holds.
    pub(crate) statuses: BTreeMap<Name, Status>,
    /// Whether an attempt of the running declaration's serial was rejected, as the log holds it:
    /// a build of a store path a host holds, or a host's switch.
    pub(crate) rejected: bool,
}

impl Observed {
    /// Returns what the operator `operator`'s kernel `kernel` observes: the hosts and the log,
    /// and each status and rejected attempt the log holds where a declaration runs and the log
    /// answered. Before the locket's first, there is no log to read.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Operator::running`], and [`Refusal::Unreachable`] where the log
    /// does not answer.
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

    /// Returns the declaration running.
    fn declaration(&self) -> Option<&Declaration> {
        self.running.as_ref().map(|running| &running.declaration)
    }

    /// Returns the serial the deploy states: the one after the declaration running, or 1.
    fn serial(&self) -> u64 {
        self.declaration()
            .map_or(1, |declaration| declaration.serial + 1)
    }

    /// Returns the hosts that answered that they hold a declaration.
    fn holding(&self) -> BTreeSet<Name> {
        let holding = self.serials.iter().filter(|(_, serial)| serial.is_some());
        holding.map(|(host, _)| host.clone()).collect()
    }

    /// Returns the addresses of each host as its kernel's status holds them.
    fn addresses(&self) -> BTreeMap<Name, Vec<String>> {
        let held = self.statuses.iter().map(|(host, status)| {
            let addresses = status.addresses.iter().map(ToString::to_string);
            (host.clone(), addresses.collect())
        });
        held.collect()
    }

    /// Returns the host of `locket` that `machine` is brought in as: a Mac a person brings, of
    /// its name, whose kernel has published no status.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Platform`] where `machine` is not of that host's platform.
    fn bring_in(&self, locket: &manifest::Locket, machine: &Machine) -> Result<Option<Name>> {
        let reported: BTreeSet<Name> = self.statuses.keys().cloned().collect();
        let brought = darwin::brought_in(locket, &machine.name, &machine.system, &reported)?;
        Ok(brought.cloned())
    }
}

/// What the steps of a deploy act on, and what they observe as they are taken.
struct Deploy<'a> {
    /// The operator's kernel.
    kernel: &'a Kernel,
    /// The operator.
    operator: &'a Operator<'a>,
    /// The plan shown, its records as the step that states them again left them.
    plan: Plan,
    /// What the plan was stated from.
    stating: &'a Stating<'a>,
    /// The providers the operator's kernel asks.
    providers: Providers<'a>,
    /// The declaration the hosts are brought to: the one running, until the plan's is signed.
    running: Option<Running>,
    /// The locket's directory, whose flake states each platform's image.
    directory: &'a Path,
    /// The file of the image of each platform realised.
    images: BTreeMap<Platform, PathBuf>,
    /// Each host that took the declaration handed to it, with the addresses it answered.
    answered: BTreeMap<Name, Vec<String>>,
    /// Each host the declaration is to be handed to whose hand has not been taken.
    unmade: BTreeSet<Name>,
    /// How following the hosts ended.
    followed: Option<Exit>,
}

impl Deploy<'_> {
    /// Takes `step`, writing what a person reads of it to `out`; returns whether it was made.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Cancelled`] and [`Refusal::Unasked`] where the person does not consent,
    /// [`Refusal::Superseded`] where another deploy published first, and the errors of the
    /// kernel, the log and `out`.
    async fn take(&mut self, step: &Step, out: &mut (dyn Write + Send)) -> Result<bool> {
        let providers = self.providers;
        match step {
            Step::Ask(question) => {
                let machine = self.operator.machine();
                let prompt = format!("{question} [y/N] ");
                let answer = machine.line(prompt, true).await;
                let answer = answer.context("failed to read the answer")?;
                let answer = answer.ok_or(Refusal::Unasked)?;
                match answer.trim().to_ascii_lowercase().as_str() {
                    "y" | "yes" => Ok(true),
                    _ => Err(Refusal::Cancelled.into()),
                }
            }
            Step::BringIn(host) => self.bring_in(host, out).await,
            Step::Image(platform) => {
                writeln!(
                    out,
                    "{}",
                    Line::status("Building", format!("image for {platform}"))
                )?;
                let machine = self.operator.machine();
                let Some(image) = image(machine, self.directory, *platform, out).await? else {
                    return Ok(false);
                };
                self.images.insert(*platform, image);
                Ok(true)
            }
            Step::Machine(asked, change) => {
                let image = self.plan.image(change).map(|platform| {
                    (self.images.get(&platform))
                        .expect("a change that makes a NixOS host is taken after its image")
                });
                let planned = plan::of(&self.plan.machines, asked);
                let streams = || vec![read(image.map(PathBuf::as_path))];
                providers.apply(planned, change, streams, out).await
            }
            Step::Machines(asked) => self.machines(asked, out).await,
            Step::Bucket(asked, change) => {
                let planned = plan::of(&self.plan.buckets, asked);
                providers.apply(planned, change, Vec::new, out).await
            }
            Step::Records => self.records(out).await,
            Step::Record(asked, change) => {
                let planned = plan::of(&self.plan.records, asked);
                providers.apply(planned, change, Vec::new, out).await
            }
            Step::Account(asked, change) => {
                let planned = plan::of(&self.plan.accounts, asked);
                providers.apply(planned, change, Vec::new, out).await
            }
            Step::Sign => {
                let serial = self.plan.declaration.serial;
                let line = Line::status("Signing", format!("declaration (serial {serial})"));
                writeln!(out, "{line}")?;
                self.sign().map(|()| true)
            }
            Step::Hand(host) => {
                writeln!(
                    out,
                    "{}",
                    Line::status("Sending", format!("declaration to {host}"))
                )?;
                self.hand(host).await;
                Ok(true)
            }
            Step::Copy(builder) => {
                let line = Line::status("Copying", format!("derivations to {builder}"));
                writeln!(out, "{line}")?;
                self.copy(builder, out).await
            }
            Step::Publish => {
                let serial = self.current().declaration.serial;
                let line = Line::status("Publishing", format!("declaration (serial {serial})"));
                writeln!(out, "{line}")?;
                (publish(self.operator, self.kernel, self.current()).await).map(|()| true)
            }
            Step::Follow => {
                let declaration = &self.current().declaration;
                let followed = watch::follow(self.kernel, declaration, &self.unmade, out).await?;
                self.followed = Some(followed);
                Ok(true)
            }
        }
    }

    /// Returns the declaration the hosts are brought to.
    fn current(&self) -> &Running {
        self.running
            .as_ref()
            .expect("a declaration runs, or is signed before a step that brings the hosts to it")
    }

    /// Brings this Mac in as `host`, on the system and under the credential the files state of
    /// it. Writes the outcome to `out`; returns whether it was brought in.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`, and an error where the files state no system of `host`.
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

    /// States the records of the hostnames again from every address observed now, a provider's
    /// listing over a host's answer to its hand over its status, and asks each zone's provider its
    /// plan of them, writing each plan to `out`: the plan's records, none pending. Where the files
    /// refuse the records or a provider answers no plan, writes why and leaves the plan as it
    /// was. Returns whether the records were planned again.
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
        let records = providers.plan(providers.zones(&addressed)).await;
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

    /// Asks the provider of `asked`, an account that awaited its host, its plan of the machines
    /// stated of it, writing the plan to `out`. Where it makes what was consented to, the plan's
    /// machines hold it, and so its changes are steps; else writes why, and leaves the plan as it
    /// was. Returns whether it was planned.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn machines(
        &mut self,
        asked: &plan::Asked,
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
        if let Err(late) = step::consented(&planned.stated, changes) {
            let line = Line::error(format!("failed to plan machines in {asked}: {late}"));
            writeln!(out, "{line}")?;
            return Ok(false);
        }
        self.plan.awaiting.remove(awaiting);
        self.plan.machines.push(planned);
        Ok(true)
    }

    /// Signs the plan's declaration under the locket's key, after the one running, and has the
    /// operator's kernel keep it, unpublished: the declaration the hosts are brought to.
    ///
    /// # Errors
    ///
    /// Returns the error of the kernel that refuses it.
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

    /// Hands `host` the declaration the hosts are brought to, within [`QUIET`] where a plan makes
    /// its machine, else [`HANDED`], and keeps the addresses it answers with.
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
        self.unmade.remove(host);
    }

    /// Copies `builder` the derivations it builds of the declaration the hosts are brought to
    /// that its store lacks, from this machine's store. Writes a line where it is not copied;
    /// returns whether it was.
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

/// Returns each host's credential of `locket`, which the key `root` derives on its relay.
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

/// Publishes the declaration of `current` on the log, conditional on the log as it was observed,
/// or as it is read now where it did not answer then ([`operator::after`]); a declaration the log
/// holds is not published again. Where the log has moved since it was read, it is read again: it
/// holds the declaration where an append landed and its answer was lost.
///
/// # Errors
///
/// Returns [`Refusal::Superseded`] where another declaration was published after it,
/// [`Refusal::Unreachable`] where the log does not answer, and the errors of the log.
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

/// Copies `builder` of `declaration` the closure of `derivations` its store lacks; asks again
/// what it lacks and sends it again with [`BACKOFF`] while it answers `retry`, until [`ASK`] has
/// passed.
///
/// # Errors
///
/// Returns nix's error, the request's, or an error where no component of `builder` exports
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

/// Realises the image of `platform` the locket's flake in `directory` states through nix on
/// `machine`, and returns its file; writes a line where it fails to, and returns `None`.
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

/// Returns the stream of the bytes of the file `image`, opened as the stream is first read, or
/// an empty stream where there is none.
fn read(image: Option<&Path>) -> BoxStream<'static, schema::Result<Bytes>> {
    let Some(image) = image else {
        return stream::empty().boxed();
    };
    let file = stream::once(tokio::fs::File::open(image.to_owned()));
    let content = file.map_ok(ReaderStream::new).try_flatten();
    let content = content.map_err(|error| schema::Error::Retry(error.to_string()));
    content.boxed()
}

/// Returns the absolute path `path` under `root`.
fn under(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::net::IpAddr;

    use schema::Name;
    use schema::kernel::Status;
    use schema::test::{CLOUD, GUEST, LAPTOP};

    use super::Observed;
    use crate::plan;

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
