//! The deploy: the locket's files stated as one declaration, shown, and on consent made so.
//!
//! [`deploy()`] is its stages in order, each a function:
//!
//! 1. [`Declaring::read`]: nix evaluates the files once
//!    ([`Nix::evaluate`](crate::nix::Nix::evaluate)), and each app's flake; the declaration is
//!    stated from them, the release and what the key derives. Each host's system and each app is
//!    a store path and the derivation that makes it: nothing need be built for it to be stated.
//!    A refusal here changes nothing, as the operator's kernel has not started.
//! 2. [`Observed::read`]: the operator's kernel learns the declaration running from the hosts and
//!    the log, handing it to each host that missed it ([`Operator::running`]), and each host's
//!    status: whether this Mac is brought in, and the addresses of a host no provider lists. The
//!    declaration is stated at the serial after the one running.
//! 3. [`Plan::ask`]: each provider is asked its plan. The [`Plan`] is shown; `diff` stops here.
//! 4. [`consented`], then [`make`]: this Mac is brought in where the files name it, the image of
//!    each machine made is realised, and each provider applies its plan.
//! 5. [`sign`]: the declaration is signed and kept by the operator's kernel, unless it states what
//!    the one running states and no attempt of that serial was rejected, in which case the one
//!    running is kept as it is.
//! 6. [`hand`]: each host that does not keep it is handed it, so a host with no log yet takes
//!    it; [`copy`]: each builder is copied the derivations it builds that its store lacks, from
//!    this machine's store, before any builder is told to build them; [`publish`]: the
//!    declaration is published on the log where its newest is another, which tells every host.
//! 7. [`follow`](watch::follow): each host is followed until it runs the declaration, an attempt
//!    of its serial failed, or nothing has moved for [`QUIET`].

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal as _, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use backon::Retryable as _;
use identity::{Credential, Names, Root, Seed};
use kernel::{Kernel, Message};
use log::{Put, When};
use manifest::{Class, Evaluated, Keys, Manifest};
use schema::declaration::{Component, Declaration, Platform, Signed};
use schema::kernel::Status;
use schema::nix::{Import, Missing, STORE, StorePath};
use schema::{Event as _, Name, native, setting};
use tokio::time::Instant;

use crate::nix::Nix;
use crate::operator::{ASK, BACKOFF, HANDED, Opened, ask, hand, reached};
use crate::plan::{self, Plan, Providers, Stating};
use crate::watch::{self, QUIET};
use crate::{Address, Exit, Line, Machine, Mark, Operator, Running, Within, darwin};

/// How a person consents to a deploy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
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
    #[error("nix refused the files")]
    Nix(#[source] crate::nix::Error),
    /// A path the command grants is not under its kernel's root.
    #[error("`{}` is not under the kernel's root", .0.display())]
    Outside(PathBuf),
    /// The operator's kernel keeps a declaration, and the log does not answer.
    #[error("the log does not answer")]
    Unreachable(#[source] log::Error),
    /// No host keeps a declaration, and the operator's kernel keeps none.
    #[error("no declaration is published")]
    Undeclared,
    /// The deploy changes something, and standard input is no terminal to ask at.
    #[error("standard input is not a terminal to ask at; pass `--yes` to consent")]
    Unasked,
    /// The person did not consent.
    #[error("deploy cancelled")]
    Cancelled,
    /// Another deploy published a declaration after the one this deploy read.
    #[error("another deploy published a declaration first")]
    Superseded,
    /// This machine is named as a Mac the files state, to be brought in, and is of another
    /// platform.
    #[error("this machine is `{host}`, which the files state on {stated}, and is {machine}")]
    Platform {
        /// The host.
        host: Name,
        /// The host's platform, as the files state it.
        stated: Platform,
        /// Nix's system of this machine.
        machine: String,
    },
    /// This machine is no host of a locket, and `-C` names no locket's files.
    #[error("this machine is no host of a locket; name the locket's files with `-C`")]
    Unfound,
    /// The command names a locket other than the one this machine is a host of.
    #[error("this machine is a host of the locket `{member}`, not `{named}`")]
    Foreign {
        /// The locket the command names.
        named: Name,
        /// The locket this machine is a host of.
        member: Name,
    },
    /// Another deploy of the locket runs on this machine.
    #[error("another deploy of `{0}` runs on this machine")]
    Locked(Name),
}

/// Deploys the locket `locket` of the files `within` finds, or the one they state, under the key
/// `root`, from `machine`: states the declaration, shows the plan, and as `consent` allows makes
/// it so and follows every host to it, writing what a person reads to `out`.
///
/// # Errors
///
/// Returns a [`Refusal`] before anything outside the locket changes, and the errors of the files,
/// the kernel, the log and `out`.
pub async fn deploy(
    root: &Seed<Root>,
    within: &Within,
    locket: Option<&Name>,
    machine: Machine,
    consent: Consent,
    out: &mut (dyn Write + Send),
) -> Result<Exit> {
    let declaring = Declaring::read(root, within, locket, &machine).await?;
    let operator = Operator::new(root, Address::from(&declaring.opened.locket), machine);
    let _held = operator.lock()?;
    let kernel = operator.kernel(declaring.command.clone()).await?;
    let observed = Observed::read(&operator, &kernel).await?;
    let mut declared = declaring.declared.clone();
    declared.declaration.serial = observed.serial();
    let manifest = declaring.manifest();
    let records = |listed: &BTreeMap<Name, Vec<String>>, making: &BTreeSet<Name>| {
        manifest.records(&observed.addresses(listed), making)
    };
    let stating = Stating {
        running: observed.declaration(),
        declared: &declared,
        keys: &declaring.keys,
        records: &records,
        bring_in: observed.bring_in(&declaring.opened.locket, operator.machine())?,
    };
    let providers = Providers {
        kernel: &kernel,
        command: &declaring.command,
        accounts: &declaring.opened.directory.files.accounts,
    };
    let plan = Plan::ask(providers, &stating)
        .await
        .map_err(Refusal::Manifest)?;
    let rejected = rejected(&kernel, observed.running.as_ref(), &plan).await?;
    write!(out, "{plan}")?;
    if rejected {
        let text = format!(
            "an attempt of serial {} was rejected: the declaration is signed again at serial {}",
            declared.declaration.serial - 1,
            declared.declaration.serial,
        );
        writeln!(out, "{}", Line::new(Mark::Note, text))?;
    }
    if consent == Consent::Diff || plan.failed() {
        return Ok(if plan.failed() {
            Exit::Failed
        } else {
            Exit::Converged
        });
    }
    consented(&plan, rejected, consent).await?;
    if !make(&operator, &plan, &stating, providers, out).await? {
        return Ok(Exit::Failed);
    }
    let current = sign(&kernel, &operator, observed.running, &plan, rejected)?;
    let behind = watch::behind(&current.declaration, &observed.serials);
    let within = |host: &Name| {
        if plan.making().contains(host) {
            QUIET
        } else {
            HANDED
        }
    };
    hand(&kernel, &behind, &current.signed, within).await;
    if !copy(&kernel, operator.machine().nix(), &current.declaration, out).await? {
        return Ok(Exit::Failed);
    }
    if !current.published {
        publish(&kernel, &current).await?;
    }
    watch::follow(&kernel, &current.declaration, out).await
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
        let directory = within.files();
        let nix = machine.nix();
        let printed = nix.evaluate(directory).await.map_err(Refusal::Nix)?;
        let opened = Opened::read(directory, &printed.lockets, locket)?;
        let mut evaluated = Evaluated::hosts(&printed).map_err(Refusal::Manifest)?;
        for (name, source) in manifest::apps(&opened.locket).map_err(Refusal::Manifest)? {
            let app = nix.app(&source).await.map_err(Refusal::Nix)?;
            evaluated.apps.insert(name, app);
        }
        let release = machine.release.stated()?;
        let tokens = opened.directory.tokens(root)?;
        let files = &opened.directory.files;
        let command = manifest::command(files, &release, &tokens, &given(machine)?)
            .map_err(Refusal::Manifest)?;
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
/// of the one each host that answered keeps, and each host's newest status.
#[derive(Debug)]
struct Observed {
    running: Option<Running>,
    serials: BTreeMap<Name, Option<u64>>,
    statuses: BTreeMap<Name, Status>,
}

impl Observed {
    /// Returns what the operator `operator`'s kernel `kernel` observes: the hosts and the log,
    /// and each status the log holds where a declaration runs. Before the locket's first, there
    /// is no log to read.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Operator::running`], and [`Refusal::Unreachable`] where the log
    /// does not answer.
    async fn read(operator: &Operator<'_>, kernel: &Kernel) -> Result<Observed> {
        let (running, serials) = operator.running(kernel).await?;
        let statuses = match running {
            Some(_) => reached(|| watch::statuses(kernel.log()))
                .await
                .map_err(Refusal::Unreachable)?,
            None => BTreeMap::new(),
        };
        Ok(Observed {
            running,
            serials,
            statuses,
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

    /// Returns the addresses of each host: as its machine's provider lists them in `listed`, or
    /// else as its kernel's status holds them, as of a machine a person brings.
    fn addresses(&self, listed: &BTreeMap<Name, Vec<String>>) -> BTreeMap<Name, Vec<String>> {
        let held = self.statuses.iter().map(|(host, status)| {
            let addresses = status.addresses.iter().map(ToString::to_string);
            (host.clone(), addresses.collect())
        });
        held.chain(listed.clone()).collect()
    }

    /// Returns the host of `locket` that `machine` is brought in as: a Mac a person brings, of
    /// its name, whose kernel has published no status.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Platform`] where `machine` is not of that host's platform.
    fn bring_in(&self, locket: &manifest::Locket, machine: &Machine) -> Result<Option<Name>> {
        let reported: BTreeSet<Name> = self.statuses.keys().cloned().collect();
        Ok(darwin::brought_in(locket, machine, &reported)?.cloned())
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

/// Returns whether `plan` states what `running` states and an attempt of its serial was
/// rejected, as the log of `kernel` holds it: the declaration is then signed again at the next
/// serial.
///
/// # Errors
///
/// Returns [`Refusal::Unreachable`] where the log does not answer.
async fn rejected(kernel: &Kernel, running: Option<&Running>, plan: &Plan) -> Result<bool> {
    let held = running.map(|running| &running.declaration);
    match held.filter(|held| plan::same(held, plan.declaration())) {
        Some(held) => watch::rejected(kernel, held).await,
        None => Ok(false),
    }
}

/// Returns once the person consents to `plan`, as `consent` allows: at the terminal where it
/// changes something or signs again what was `rejected`.
///
/// # Errors
///
/// Returns [`Refusal::Cancelled`] where the person does not consent, and the errors of
/// [`confirm`].
async fn consented(plan: &Plan, rejected: bool, consent: Consent) -> Result<()> {
    let asked = (plan.changes() || rejected) && consent == Consent::Ask;
    if asked && !confirm(plan.question()).await? {
        return Err(Refusal::Cancelled.into());
    }
    Ok(())
}

/// Makes what `plan` changes beside the hosts: brings this Mac in where it names it, on the
/// system and under the credential `stating` states of it; realises the image of each machine it
/// makes; and has each provider apply its plan. Writes each outcome to `out`; returns whether
/// each was made.
///
/// # Errors
///
/// Returns the errors of `out`, and of the records planned again.
async fn make(
    operator: &Operator<'_>,
    plan: &Plan,
    stating: &Stating<'_>,
    providers: Providers<'_>,
    out: &mut (dyn Write + Send),
) -> Result<bool> {
    if let Some(host) = plan.bring_in() {
        writeln!(out, "{}", darwin::bringing(host))?;
        let system = (stating.declared.declaration.hosts.get(host))
            .and_then(|stated| stated.system.as_ref())
            .context("the Mac brought in states a system")?;
        let credential = stating.keys.credentials[host].to_bytes().to_vec();
        let brought = darwin::bring_in(operator.machine(), &system.derivation, &credential).await;
        writeln!(out, "{}", darwin::brought(host, &brought))?;
        if brought.is_err() {
            return Ok(false);
        }
    }
    Ok(images(operator.machine(), plan, out).await? && plan.apply(providers, stating, out).await?)
}

/// Returns the declaration the deploy brings the hosts to: `plan`'s, signed under the locket's
/// key at its serial and kept by `kernel`, unpublished; or `running` as it is, where `plan`
/// states what it states and no attempt of its serial was `rejected`.
///
/// # Errors
///
/// Returns the error of the kernel that refuses it.
fn sign(
    kernel: &Kernel,
    operator: &Operator<'_>,
    running: Option<Running>,
    plan: &Plan,
    rejected: bool,
) -> Result<Running> {
    let after = match running {
        Some(running) if !plan.declares() && !rejected => return Ok(running),
        Some(running) => running.after,
        None => None,
    };
    let declaration = plan.declaration();
    let signed = Signed::sign(declaration, &operator.seed());
    kernel
        .declare(signed.clone())
        .map_err(|error| anyhow!(error).context("the kernel refused the declaration"))?;
    Ok(Running {
        signed,
        declaration: declaration.clone(),
        after,
        published: false,
    })
}

/// Publishes the declaration of `current` on the log, conditional on the log's newest being the
/// one it was observed after, or there being none.
///
/// # Errors
///
/// Returns [`Refusal::Superseded`] where another declaration was published after it, and the
/// errors of the log.
async fn publish(kernel: &Kernel, current: &Running) -> Result<()> {
    let put = Put {
        topic: Signed::TOPIC,
        key: String::new(),
        value: Some(schema::encode(&current.signed)),
        when: Some(current.after.map_or(When::Absent, When::At)),
    };
    let log = kernel.log();
    match reached(|| log.append(vec![put.clone()])).await {
        Ok(_) => Ok(()),
        Err(log::Error::Conflict { .. }) => Err(Refusal::Superseded.into()),
        Err(error) => Err(anyhow!(error).context("failed to publish the declaration")),
    }
}

/// Copies each builder of `declaration` the derivations it builds that its store lacks: the
/// closure of each in this machine's store, less what the builder holds, exported by `nix` here
/// and imported there. Writes a line of each builder not copied; returns whether each holds them.
///
/// # Errors
///
/// Returns the error of `out`.
async fn copy(
    kernel: &Kernel,
    nix: Nix<'_>,
    declaration: &Declaration,
    out: &mut (dyn Write + Send),
) -> Result<bool> {
    let mut copied = true;
    for builder in &declaration.builders {
        let derivations: BTreeSet<StorePath> = declaration
            .builds(builder)
            .map(|built| built.derivation.path.clone())
            .collect();
        if derivations.is_empty() {
            continue;
        }
        if let Err(error) = copy_to(kernel, nix, declaration, builder, &derivations).await {
            copied = false;
            let text = format!("{builder}: not copied its derivations: {error:#}");
            writeln!(out, "{}", Line::new(Mark::Failed, text))?;
        }
    }
    Ok(copied)
}

/// Copies `builder` of `declaration` the closure of `derivations` its store lacks; asks again
/// what it lacks and sends it again with [`BACKOFF`] while it answers `retry`, until [`ASK`] has
/// passed.
///
/// # Errors
///
/// Returns nix's error, the request's, or an error where no component of `builder` exports
/// `locket:nix/store`.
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
                && component.world.exports.iter().any(|export| export == STORE)
        })
        .map(|(name, _)| name.clone())
        .with_context(|| format!("no component of `{builder}` exports `{STORE}`"))?;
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

/// Returns the directory of the images the providers of the command's kernel make machines from,
/// in the machine's state: each a copy of the image of the release a deploy realised.
fn images_of(machine: &Machine) -> PathBuf {
    machine.directories.state.join("images")
}

/// Returns the directory of the guests the machine runs, in its state, which a provider of guests
/// writes each guest's disk in.
fn guests_of(machine: &Machine) -> PathBuf {
    machine.directories.state.join("guests")
}

/// Returns the settings the command gives the components of its kernel: the directory of images
/// and the directory of guests, as a grant under the kernel's root names each.
///
/// # Errors
///
/// Returns [`Refusal::Outside`] where one is not under the kernel's root.
pub fn given(machine: &Machine) -> Result<BTreeMap<String, String>, Refusal> {
    let root = &machine.directories.root;
    let images = granted(root, &images_of(machine))?;
    let guests = granted(root, &guests_of(machine))?;
    Ok(BTreeMap::from([
        (setting::IMAGES.to_owned(), images),
        (setting::GUESTS.to_owned(), guests),
    ]))
}

/// Realises the image of the release of each platform `plan` makes a machine of, through nix, and
/// copies it into the directory of images, as its provider reads it; writes a line of each it
/// fails to. Returns whether each was copied.
///
/// # Errors
///
/// Returns the error of `out`.
async fn images(machine: &Machine, plan: &Plan, out: &mut (dyn Write + Send)) -> Result<bool> {
    let platforms: BTreeSet<Platform> = plan
        .making()
        .iter()
        .filter_map(|host| plan.declaration().hosts.get(host))
        .map(|host| host.platform)
        .filter(|&platform| Class::from(platform) == Class::Nixos)
        .collect();
    let mut copied = true;
    for platform in platforms {
        let image = manifest::image(platform);
        let realised = async {
            let flake = machine
                .release
                .flake
                .as_deref()
                .context("no release flake: `LOCKET_FLAKE` is not set")?;
            let output = PathBuf::from(machine.nix().image(flake, platform).await?.to_string());
            let directory = images_of(machine);
            std::fs::create_dir_all(&directory)
                .with_context(|| format!("failed to make `{}`", directory.display()))?;
            let from =
                under(&machine.directories.root, &output).join(format!("base-{platform}.raw.zst"));
            std::fs::copy(&from, directory.join(&image))
                .with_context(|| format!("failed to copy `{}`", from.display()))?;
            anyhow::Ok(())
        };
        if let Err(error) = realised.await {
            copied = false;
            let text = format!("image of {platform}: {error:#}");
            writeln!(out, "{}", Line::new(Mark::Failed, text))?;
        }
    }
    Ok(copied)
}

/// Returns the absolute path `path` under `root`.
fn under(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

/// Returns `path` as a `filesystem` grant names it: absolute, under the kernel's `root`.
///
/// # Errors
///
/// Returns [`Refusal::Outside`] for a path not under `root`.
fn granted(root: &Path, path: &Path) -> Result<String, Refusal> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Refusal::Outside(path.to_owned()))?;
    Ok(Path::new("/").join(relative).display().to_string())
}

/// Asks `question` at the terminal, and returns whether the answer is `y` or `yes`.
///
/// # Errors
///
/// Returns [`Refusal::Unasked`] where standard input is no terminal, and the error of reading
/// it.
async fn confirm(question: String) -> Result<bool> {
    let read = tokio::task::spawn_blocking(move || -> Result<bool> {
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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::net::IpAddr;

    use schema::Name;
    use schema::kernel::Status;
    use schema::test::{CLOUD, GUEST};

    use super::Observed;

    #[test]
    fn a_hosts_addresses_are_its_providers_listing_else_its_kernels_status() {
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
            ]),
        };
        let listed = BTreeMap::from([(CLOUD, vec!["203.0.113.9".to_owned()])]);
        let expected = BTreeMap::from([
            (CLOUD, vec!["203.0.113.9".to_owned()]),
            (GUEST, vec!["2001:db8::2".to_owned()]),
        ]);
        assert_eq!(observed.addresses(&listed), expected);
    }
}
