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
//! 4. [`Deploy::run`]: applies the plan, unless the command is `diff` or a provider returned no
//!    plan. It runs the actions of an [`Order`], in which a failed action stops only the actions
//!    that need it ([`Step::decide`](crate::action::Step::decide)), and records how each ended in
//!    a [`Report`], which shows each as it ends and decides how the deploy ends.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use bytes::Bytes;
use futures::stream::{self, BoxStream, StreamExt as _, TryStreamExt as _};
use identity::{Root, Seed};
use kernel::{Kernel, Message};
use manifest::{Flake, Manifest, Printed, Source};
use schema::database::{Database as _, Put};
use schema::declaration::{self, Component, Declaration, Envelope, Platform};
use schema::interface::nix::COPY;
use schema::kernel::Status;
use schema::nix::{Add, Missing, StorePath};
use schema::provider::{Change, machine};
use schema::{Event as _, Name, Transient as _, native};
use tokio::time::Instant;
use tokio_util::io::ReaderStream;

use crate::action::{self, Action, Decision, Failure, Order, Outcome, Report, Signing, Unanswered};
use crate::files::Directory;
use crate::line::{Line, elapsed};
use crate::nix::Nix;
use crate::operator::{self, ASK, HANDED, REACH, reached, retried, send};
use crate::operator::{Local, Running};
use crate::plan::{self, Configured, Late, Plan, Providers};
use crate::watch::{self, QUIET, Tables};
use crate::{Address, Exit, Machine, Operator, Refusal, Within, key};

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
    let plan = Plan::ask(providers, &root, &observed, &prepared).await?;
    write!(out, "{plan}")?;
    if let Some(again) = again(&plan, &observed) {
        let text = format!(
            "{again}; signing the declaration again as serial {}",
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
    pub(crate) directory: Directory,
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
        let manifest = Manifest::new(
            &directory.files,
            &directory.locket,
            &release,
            &printed,
            &apps,
        );
        let (secrets, _) = manifest.secrets().map_err(Refusal::Manifest)?;
        let opened = (secrets.iter())
            .filter_map(|secret| match &secret.source {
                Source::Sealed(file) => Some(
                    directory
                        .open(root, file)
                        .map(|value| (file.clone(), value)),
                ),
                Source::Derived(_) => None,
            })
            .collect::<Result<_>>()?;
        let declared = manifest.declare(root, &opened).map_err(Refusal::Manifest)?;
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
        let read = running
            .as_ref()
            .filter(|running| running.published.is_some());
        let (statuses, rejected) = match read {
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
    pub(crate) fn addresses(&self) -> BTreeMap<Name, Vec<IpAddr>> {
        let reported = (self.statuses.iter())
            .map(|(host, status)| (host.clone(), status.addresses.iter().copied().collect()));
        reported.collect()
    }
}

/// The state the actions of a deploy act on, and what they learn as they run.
struct Deploy<'a> {
    /// The operator's kernel and its database.
    local: &'a Local,
    /// The operator.
    operator: &'a Operator<'a>,
    /// The plan shown.
    plan: Plan,
    /// The state the plan was computed from.
    observed: &'a Observed,
    /// The files the plan was computed from.
    prepared: &'a Prepared,
    /// The providers the operator's kernel asks.
    providers: Providers<'a>,
    /// The declaration the hosts are moved to: the running one, until the plan's is signed.
    running: Option<Running>,
    /// The image file of each platform built so far.
    images: BTreeMap<Platform, PathBuf>,
    /// Each host that accepted the declaration sent to it, with the addresses in its response.
    answered: BTreeMap<Name, Vec<IpAddr>>,
}

impl Deploy<'_> {
    /// Applies the plan, given the person's `consent`: asks the person, then runs each action of
    /// the deploy's [`Order`] that the actions before it allow
    /// ([`Step::decide`](crate::action::Step::decide)), writing to `out` each action as it starts
    /// and how it ended ([`Report::record`]), and follows the hosts, counting as failed each host
    /// the report has as uncreated. Returns [`Exit::Failed`] if an action failed or was stopped,
    /// and otherwise how following the hosts ended.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Cancelled`] and [`Refusal::Unasked`] if the person does not consent,
    /// [`Refusal::Superseded`] if another deploy published first, and the errors of the
    /// kernel, the database and `out`.
    async fn run(&mut self, consent: Consent, out: &mut (dyn Write + Send)) -> Result<Exit> {
        let again = again(&self.plan, self.observed);
        if consent == Consent::Ask && (self.plan.changes() || again.is_some()) {
            self.ask().await?;
        }
        let order = self.order();
        let mut report = Report::default();
        for stage in order.stages() {
            let mut running = Vec::new();
            for step in stage {
                match step.decide(&report) {
                    Decision::Run => running.push(step.action.clone()),
                    Decision::Stop => {
                        let lines = report.record(step.action.clone(), Outcome::Stopped);
                        write(out, lines)?;
                    }
                    Decision::Skip => {}
                }
            }
            for (action, outcome) in self.act(running, out).await? {
                write(out, report.record(action, outcome))?;
            }
        }
        let declaration = &self.current().declaration;
        let followed = watch::follow(self.local, declaration, &report.uncreated(), out).await?;
        Ok(report.exit(followed))
    }

    /// Returns the order of the deploy's actions ([`Order::of`]): the declaration is sent to
    /// each host that is [`behind`] or whose addresses are not known, and sent again to each of
    /// those that is a guest of a Mac.
    fn order(&self) -> Order {
        let (moved, observed) = (self.moved(), self.observed);
        let reported = observed.addresses();
        let unaddressed = (moved.hosts.keys())
            .filter(|host| reported.get(*host).is_none_or(Vec::is_empty))
            .cloned();
        let handed: BTreeSet<Name> = behind(moved, &observed.serials)
            .chain(unaddressed)
            .collect();
        let locket = &self.prepared.directory.locket;
        let guests = (handed.iter())
            .filter(|host| plan::mac(locket, host).is_some())
            .cloned()
            .collect();
        Order::of(&self.plan, moved, self.signing(), &handed, &guests)
    }

    /// Returns how the deploy signs the declaration: the plan's if it [`signs`] it, published
    /// before it is sent if the database answered, and otherwise none.
    fn signing(&self) -> Signing {
        let running = self.observed.running.as_ref();
        let published = running.is_some_and(|running| running.published.is_some());
        match (signs(&self.plan, self.observed), published) {
            (false, _) => Signing::Running,
            (true, false) => Signing::Signed,
            (true, true) => Signing::Reserved,
        }
    }

    /// Returns the declaration the deploy moves the hosts to: the plan's if it signs it, and
    /// otherwise the running one.
    fn moved(&self) -> &Declaration {
        match (self.signing(), self.observed.declaration()) {
            (Signing::Running, Some(running)) => running,
            _ => &self.plan.declaration,
        }
    }

    /// Performs `actions`, a stage of the deploy's order, after writing to `out` the line that
    /// shows each starting, and returns how each ended. A stage of sendings of the declaration
    /// is sent at once.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Deploy::perform`], and the error of `out`.
    async fn act(
        &mut self,
        actions: Vec<Action>,
        out: &mut (dyn Write + Send),
    ) -> Result<Vec<(Action, Outcome)>> {
        let serial = self.moved().serial;
        let hands = |action: &Action| matches!(action, Action::Hand(_) | Action::Rehand(_));
        if actions.iter().all(hands) {
            write(
                out,
                actions
                    .iter()
                    .filter_map(|action| action::started(action, serial)),
            )?;
            return Ok(self.hand(actions).await);
        }
        let mut ended = Vec::new();
        for action in actions {
            write(out, action::started(&action, serial))?;
            let outcomes = self.perform(&action, out).await?;
            ended.extend(
                outcomes
                    .into_iter()
                    .map(|outcome| (action.clone(), outcome)),
            );
        }
        Ok(ended)
    }

    /// Performs `action`, and returns how it ended: once, or once for each change of a late
    /// zone's plan.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Deploy::publish`], the kernel's if it rejects the declaration,
    /// and the error of `out`.
    async fn perform(
        &mut self,
        action: &Action,
        out: &mut (dyn Write + Send),
    ) -> Result<Vec<Outcome>> {
        Ok(match action {
            Action::Image(platform) => vec![self.image(*platform).await],
            Action::Create(host) => vec![self.create(host).await],
            Action::Apply(index, change) => {
                let planned = &self.plan.planned[*index];
                let answer = self.providers.apply(planned, change).await;
                vec![Outcome::applied(&planned.asked, change, answer)]
            }
            Action::Sign => {
                self.sign();
                vec![Outcome::Done]
            }
            Action::Reserve | Action::Publish => vec![self.publish().await?],
            Action::Declare => {
                self.declare()?;
                vec![Outcome::Done]
            }
            Action::Hand(_) | Action::Rehand(_) => {
                let handed = self.hand(vec![action.clone()]).await;
                handed.into_iter().map(|(_, outcome)| outcome).collect()
            }
            Action::Late(late) => self.late(late, out).await?,
            Action::Copy(builder) => vec![self.copy(builder).await],
        })
    }

    /// Builds the image of `platform`, and keeps its file for the machines created from it.
    async fn image(&mut self, platform: Platform) -> Outcome {
        let machine = self.operator.machine();
        match image(machine, &self.prepared.directory.path, platform).await {
            Ok(file) => {
                self.images.insert(platform, file);
                Outcome::Done
            }
            Err(error) => Outcome::Failed(Failure::Image(platform, error)),
        }
    }

    /// Has the provider apply the change that creates or replaces the machine of `host`
    /// ([`Providers::create`]), with the host's credential and, as the request's stream, its
    /// platform's image.
    async fn create(&self, host: &Name) -> Outcome {
        let creates = self.plan.creates();
        let credentials = &self.prepared.declared.credentials;
        let created = creates.get(host).and_then(|(asked, machines, change)| {
            let platform = self.plan.image(change)?;
            let image = self.images.get(&platform)?;
            Some((*asked, *machines, *change, image, credentials.get(host)?))
        });
        let Some((asked, machines, change, image, credential)) = created else {
            return Outcome::Failed(Failure::Unprovisioned(host.clone()));
        };
        let provision = machine::Provision {
            credential: credential.clone(),
        };
        let stream = || read(image);
        let created = self
            .providers
            .create(asked, machines, change, provision, stream);
        Outcome::applied(asked, change, created.await)
    }

    /// Publishes the declaration the hosts are moved to, unless the database already contains
    /// it. The append is conditional on the database's state when it was read, or on its current
    /// state if it did not respond then ([`operator::after`]). If the database has changed since
    /// it was read, it is read again, because an append may have succeeded and its response been
    /// lost. Returns [`Outcome::Published`] once it is appended, and [`Outcome::Done`] if the
    /// database already contains it.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Superseded`] if another declaration was published after it,
    /// [`Refusal::Unreachable`] if the database does not respond, and the errors of the database.
    async fn publish(&self) -> Result<Outcome> {
        let current = self.current();
        let id = self.operator.seed().id();
        let read = || async {
            let published = operator::published(self.local).await;
            let published = published.map_err(Refusal::Unreachable)?;
            Ok::<_, anyhow::Error>(operator::after(&id, current, &published)?)
        };
        let mut expected = match &current.published {
            Some(published) => operator::after(&id, current, published)?,
            None => read().await?,
        };
        let database = self.local.database();
        while let Some(at) = expected {
            let put = || {
                let body = Bytes::from(current.signed.body.clone());
                Put {
                    key: None,
                    value: Some(schema::encode(&current.signed.envelope)),
                    body: Some(stream::iter([Ok(body)]).boxed()),
                    expected: Some(at),
                }
            };
            let topic = Envelope::TOPIC;
            let appended = || database.append(&topic, vec![put()]);
            match retried(REACH, database::Error::is_transient, appended).await {
                Ok(Ok(_)) => return Ok(Outcome::Published(current.declaration.serial)),
                Ok(Err(_)) => expected = read().await?,
                Err(error) if error.is_transient() => {
                    return Err(Refusal::Unreachable(error).into());
                }
                Err(error) => {
                    return Err(anyhow!(error).context("failed to publish the declaration"));
                }
            }
        }
        Ok(Outcome::Done)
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

    /// Computes the records of the late zone `late` from every address now known, preferring a
    /// provider's listing over a host's response to the declaration it was sent, and that over
    /// its status; asks its provider for its plan of them, once, and writes the plan to `out`;
    /// refuses each change the person did not consent to, and applies the others. Returns how
    /// each ended.
    ///
    /// # Errors
    ///
    /// Returns the error of `out`.
    async fn late(&self, late: &Late, out: &mut (dyn Write + Send)) -> Result<Vec<Outcome>> {
        let machines = self.plan.machines().map(|planned| &planned.asked);
        let (listed, _) = self.providers.listed(machines).await;
        let reported = self.observed.addresses();
        let addresses = plan::addresses(&reported, &self.answered, &listed);
        let manifest = self.prepared.manifest();
        let addressed = match manifest.records(&addresses, &BTreeSet::new()) {
            Ok(addressed) => addressed,
            Err(error) => return Ok(vec![Outcome::Failed(Failure::Records(error))]),
        };
        let asked = &late.asked;
        let records = addressed.records.get(asked).cloned().unwrap_or_default();
        let configured = vec![(asked.clone(), Configured::Records(records))];
        let planned = self.providers.plan(configured).await.into_iter().next();
        let planned = planned.expect("a plan of the account asked");
        let changes = match &planned.plan {
            Ok(changes) => changes,
            Err(error) => {
                let failure = Failure::Unplanned(asked.clone(), error.clone());
                return Ok(vec![Outcome::Failed(failure)]);
            }
        };
        write(out, plan::planned(&planned))?;
        let refused: Vec<Change> = late.unconsented(changes).into_iter().cloned().collect();
        let mut outcomes = Vec::new();
        if !refused.is_empty() {
            let failure = Failure::Unconsented(asked.clone(), refused.clone());
            outcomes.push(Outcome::Failed(failure));
        }
        for change in changes.iter().filter(|change| !refused.contains(change)) {
            let answer = self.providers.apply(&planned, change).await;
            outcomes.push(Outcome::applied(asked, change, answer));
        }
        if outcomes.is_empty() {
            outcomes.push(Outcome::Done);
        }
        Ok(outcomes)
    }

    /// Returns the declaration the hosts are moved to.
    fn current(&self) -> &Running {
        self.running
            .as_ref()
            .expect("a declaration runs, or is signed before a step that brings the hosts to it")
    }

    /// Signs the plan's declaration with the locket's key, unpublished. It succeeds the running
    /// declaration and becomes the declaration the hosts are moved to.
    fn sign(&mut self) {
        let published = (self.running.as_ref()).and_then(|running| running.published.clone());
        let declaration = &self.plan.declaration;
        let signed = Envelope::seal(declaration, &self.operator.seed());
        self.running = Some(Running {
            signed,
            declaration: declaration.clone(),
            published,
        });
    }

    /// Declares the declaration the hosts are moved to to the operator's kernel, which then
    /// reaches the database's primary and each host that it names. A serial is reserved before,
    /// with the primary of the running declaration, which is the one that stores it.
    ///
    /// # Errors
    ///
    /// Returns the kernel's error if it rejects the declaration.
    fn declare(&self) -> Result<()> {
        let signed = &self.current().signed;
        (self.local.kernel)
            .declare(signed.clone())
            .map_err(|error| anyhow!(error).context("kernel rejected the declaration"))?;
        Ok(())
    }

    /// Sends the declaration the hosts are moved to to the host of each of `actions` at once,
    /// and stores the addresses in each response. A host is given [`QUIET`] to accept it if it
    /// is sent it again or its machine is being created, and otherwise [`HANDED`]. Returns how
    /// each ended: done, or unanswered, with how the host can still receive it.
    async fn hand(&mut self, actions: Vec<Action>) -> Vec<(Action, Outcome)> {
        let created = self.plan.creates();
        let mut within = BTreeMap::new();
        for action in &actions {
            let (Action::Hand(host) | Action::Rehand(host)) = action else {
                continue;
            };
            let again = matches!(action, Action::Rehand(_)) || created.contains_key(host);
            within.insert(host.clone(), if again { QUIET } else { HANDED });
        }
        let hosts: Vec<Name> = within.keys().cloned().collect();
        let signed = &self.current().signed;
        let handed = operator::hand(&self.local.kernel, &hosts, signed, |host| within[host]);
        let answered = handed.await;
        let ended = actions.into_iter().filter_map(|action| {
            let (Action::Hand(host) | Action::Rehand(host)) = &action else {
                return None;
            };
            let outcome = if answered.contains_key(host) {
                Outcome::Done
            } else {
                Outcome::Unanswered(self.unanswered(host))
            };
            Some((action, outcome))
        });
        let ended: Vec<(Action, Outcome)> = ended.collect();
        self.answered.extend(answered);
        ended
    }

    /// Returns how `host`, which did not accept the declaration, can still receive it: from its
    /// Mac if it is a guest, from a person if it is a machine a person installs, and otherwise
    /// from the database once it starts.
    fn unanswered(&self, host: &Name) -> Unanswered {
        let locket = &self.prepared.directory.locket;
        let installed = (self.moved().hosts.get(host)).is_some_and(|host| host.machine.is_none());
        match plan::mac(locket, host) {
            Some(mac) => Unanswered::Guest(mac.clone()),
            None if installed => Unanswered::Installed,
            None => Unanswered::Provided,
        }
    }

    /// Copies to `builder`, from this machine's store, the derivations it builds for the
    /// declaration the hosts are moved to that are missing from its store.
    async fn copy(&self, builder: &Name) -> Outcome {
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
        match copied.await {
            Ok(()) => Outcome::Done,
            Err(error) => Outcome::Failed(Failure::Uncopied(builder.clone(), error)),
        }
    }
}

/// Writes each of `lines` to `out`.
///
/// # Errors
///
/// Returns the error of `out`.
fn write(out: &mut (dyn Write + Send), lines: impl IntoIterator<Item = Line>) -> Result<()> {
    for line in lines {
        writeln!(out, "{line}")?;
    }
    Ok(())
}

/// Returns whether a deploy signs the plan's declaration: it differs from the running one, or the
/// running one is signed [`again`].
fn signs(plan: &Plan, observed: &Observed) -> bool {
    plan.declares() || again(plan, observed).is_some()
}

/// Returns why the running declaration, which `plan` does not change, is signed again as the next
/// serial, or `None` if it is not. A host's attempt at a serial is the one the database records,
/// so each host attempts a new serial where those records do not say what it runs:
///
/// - The database records a rejected attempt, which is final for its serial.
/// - The database did not respond, and its host did not answer with a declaration it stores. A
///   host that lost its disk stores none, and as an empty primary it begins under the epoch of the
///   new serial.
/// - A host whose kernel applied the serial was created again, so the database records what the
///   machine before it did: the host stores no declaration, or the plan creates its machine.
fn again(plan: &Plan, observed: &Observed) -> Option<String> {
    let running = observed.running.as_ref().filter(|_| !plan.declares())?;
    let serial = running.declaration.serial;
    if observed.rejected {
        return Some(format!("serial {serial} was rejected"));
    }
    let stored = observed.serials.get(&running.declaration.database);
    if running.published.is_none() && stored.copied().flatten().is_none() {
        let lost = format!("the database may have lost its records of serial {serial}");
        return Some(lost);
    }
    let creates = plan.creates();
    let created = running.declaration.hosts.keys().find(|host| {
        let empty = observed.serials.get(*host) == Some(&None) || creates.contains_key(*host);
        let applied = observed.statuses.get(*host);
        empty && applied.is_some_and(|status| status.serial == Some(serial))
    });
    created.map(|host| format!("`{host}` was created again since it applied serial {serial}"))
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

/// Copies to `builder` of `declaration` the part of the closure of `derivations` missing from
/// its store: the narinfo of each path as this machine's store registers it, signed with
/// `secret`, the key the declaration names as its `operator_key`, and its NAR. While
/// the builder responds `retry`, asks again for the missing paths and sends them again,
/// [`retried`] for up to [`ASK`].
///
/// # Errors
///
/// Returns nix's error, the request's error, or [`Refusal::Unexported`] unless exactly
/// one component of `builder` exports `locket:nix/copy`.
async fn copy_to(
    kernel: &Kernel,
    nix: Nix<'_>,
    (declaration, secret): (&Declaration, &[u8; 32]),
    builder: &Name,
    derivations: &BTreeSet<StorePath>,
) -> Result<()> {
    let store = declaration::exporter(&declaration.components, builder, &COPY);
    let store = store.map_err(Refusal::from)?;
    let derivations: Vec<StorePath> = derivations.iter().cloned().collect();
    let requisites = nix.requisites(&derivations).await?;
    let sender = native::KERNEL;
    let add = || async {
        let request = Missing {
            paths: requisites.clone(),
        };
        let message = || Message::from(request.clone());
        let missing = send(kernel, Some(builder), store, message, ASK).await?;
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
        let added = kernel.request::<Add>(&sender, Some(builder), store, message);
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
/// `machine`, and returns its file.
///
/// # Errors
///
/// Returns nix's error.
async fn image(machine: &Machine, directory: &Path, platform: Platform) -> Result<PathBuf> {
    let output = machine.nix().image(directory, platform).await?.to_string();
    let output = machine.path(Path::new(&output));
    Ok(output.join(format!("base-{platform}.raw.zst")))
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

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeMap;

    use schema::Name;
    use schema::declaration::{Declaration, Envelope};
    use schema::kernel::Status;
    use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET};

    use super::{Observed, behind, read, signs};
    use crate::operator::Running;
    use crate::plan::Plan;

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
            planned: Vec::new(),
            late: Vec::new(),
            unaccessed: Vec::new(),
            unlisted: Vec::new(),
        }
    }

    /// The state a deploy observes if the canonical declaration is running at serial 1, every
    /// host has it stored, and the database did not respond.
    fn observed() -> Observed {
        let declaration = schema::test::declaration();
        let signed = Envelope::seal(&declaration, &schema::test::root(0).child(&LOCKET));
        let serials = declaration.hosts.keys().map(|host| (host.clone(), Some(1)));
        Observed {
            serials: serials.collect(),
            running: Some(Running {
                signed,
                declaration,
                published: None,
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
    fn a_declaration_is_signed_again_where_its_database_may_have_lost_its_records() {
        let current = observed();
        let running = (current.running.as_ref()).map(|running| &running.declaration);
        let mut empty = observed();
        empty.serials.insert(CLOUD, None);
        let mut silent = observed();
        silent.serials.remove(&CLOUD);
        let mut without_replica = observed();
        without_replica.serials.insert(GUEST, None);
        let signed = [&empty, &silent, &without_replica];
        let signed = signed.map(|observed| signs(&plan(running, 2), observed));
        assert_eq!(signed, [true, true, false]);
    }

    #[test]
    fn a_declaration_is_signed_again_where_a_host_that_applied_it_was_created_again() {
        let applied = |serial: u64| {
            let mut observed = observed();
            observed.serials.insert(GUEST, None);
            let status = Status {
                serial: Some(serial),
                ..schema::test::status(&schema::test::declaration(), &GUEST)
            };
            observed.statuses.insert(GUEST, status);
            observed
        };
        let current = observed();
        let running = (current.running.as_ref()).map(|running| &running.declaration);
        let signed = [applied(1), applied(0)];
        let signed = signed.map(|observed| signs(&plan(running, 2), &observed));
        assert_eq!(signed, [true, false]);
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
}
