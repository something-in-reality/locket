//! The deploy: from the locket's files to every host running the declaration they state.
//!
//! One function states the declaration, [`manifest::declare`], from the files and what exists; a
//! deploy calls it each time what exists changes:
//!
//! 1. Before anything runs: the files, the release, the keys and the tokens. Stated with nothing
//!    evaluated, the declaration names the components the operator's kernel runs, which it
//!    starts with them.
//! 2. The running declaration ([`running`]): each host the files name is asked for the one it
//!    keeps, at once, and the newest is handed to the operator's kernel; then the log's newest is
//!    the one running. Where no host answers and the kernel keeps none, this is the locket's first
//!    deploy, whose declaration is serial 1.
//! 3. `evaluate`: what nix states of the files. The declaration again, now with each sealed file
//!    each host reads sealed to it, each app a build already made, and the system the running
//!    declaration names of each host; each provider's plan; all shown with the notes of the
//!    files, every grant and what is to build, and whether this machine is a Mac to bring in
//!    ([`darwin`](crate::darwin)). `diff` stops here.
//! 4. On consent: this Mac is brought in, its system built and activated here; each plan is
//!    applied; the newest declaration, that one where it differs from the one running and else
//!    the one running, is handed to each of its hosts that has not answered that it keeps it, a
//!    machine this deploy made waited for, any other tried once; then a declaration that differs
//!    is kept and published. A host the handover does not reach takes it from the log.
//! 5. `build`: what is unbuilt is published and waited for, the system of a Mac brought in among
//!    it, which its own builder realises from what its store holds. A failed build ends the
//!    deploy, and no host changes; a build no builder moves for [`QUIET`] ends it unfinished, as
//!    following does.
//! 6. The declaration of everything built is signed at the next serial and published, where it
//!    differs; then each host is followed until it runs it ([`follow`](crate::follow)).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal as _, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use identity::{Credential, Id, Locket, Names, RelayUrl, Root, Seed};
use kernel::{Directories, Kernel};
use log::{Offset, Put, Table, When};
use manifest::{Declared, Exists, Membership, Stated};
use schema::declaration::{Component, Declaration, Signed};
use schema::deploy::{self, Build, Evaluated};
use schema::interface::{ACCOUNT, DEPLOY, MACHINE};
use schema::kernel::{Declare, Declared as Kept};
use schema::native::Request;
use schema::nix::{Run, State, StorePath};
use schema::provider::{self as providers, Apply, Change, Outcome, Plan, Update, dns, machine};
use schema::{Name, native, setting};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::darwin::{self, Machine};
use crate::files::Directory;
use crate::follow::{self, QUIET};
use crate::render::{self, Line, Mark};
use crate::send::{self, ASK};
use crate::{Command, Exit, Operator, Release, Within};

/// What a person asked of a deploy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// Shows what would change, and changes nothing.
    pub diff: bool,
    /// Consents to the changes without asking.
    pub yes: bool,
}

/// Why the command refuses, before anything outside the locket changes.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The files state no declaration.
    #[error(transparent)]
    Manifest(manifest::Error),
    /// A path the command grants is not under its kernel's root.
    #[error("`{}` is not under the kernel's root", .0.display())]
    Outside(PathBuf),
    /// The operator's kernel keeps a declaration, and the log does not answer.
    #[error("the log does not answer")]
    Unreachable(#[source] log::Error),
    /// No host keeps a declaration, and the operator's kernel keeps none.
    #[error("no declaration is published")]
    Undeclared,
    /// No one component the operator's kernel runs exports the interface.
    #[error("no one component of the command exports `{0}`")]
    Unexported(&'static str),
    /// `deploy` refused to evaluate the files.
    #[error("{0}")]
    Evaluation(String),
    /// The deploy changes something, and standard input is no terminal to ask at.
    #[error("standard input is not a terminal to ask at; pass `--yes` to consent")]
    Unasked,
    /// The person did not consent.
    #[error("deploy cancelled")]
    Cancelled,
    /// Another deploy published a declaration after the one this deploy read.
    #[error("another deploy published a declaration first")]
    Superseded,
    /// A host's system or an app is not built after the build.
    #[error("not built: {}", .0.join(", "))]
    Unbuilt(Vec<String>),
    /// This machine is named as a Mac the files state, to be brought in, and is of another
    /// platform.
    #[error("this machine is `{host}`, which the files state on {stated}, and is {machine}")]
    Platform {
        /// The host.
        host: Name,
        /// The host's platform, as the files state it.
        stated: schema::declaration::Platform,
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
    /// Another command of the locket on this machine keeps its store on disk: a `deploy`, `diff`
    /// or `cost` runs.
    #[error("another `locket` command holds the state of `{0}` on this machine")]
    Locked(Name),
}

/// Where the operator's kernel keeps `blob`'s store, and whether it runs the release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Store {
    /// In memory, holding nothing, with no release: the kernel of `status` and `logs`, which
    /// takes no lock.
    Memory,
    /// On disk under the locket's state, under the lock [`lock`] takes, with the release: the
    /// kernel of `deploy`, `diff` and `cost`, the NARs of whose cache outlive the command.
    Disk,
}

/// The file of a locket's state whose lock a command that keeps its store on disk holds.
const LOCK: &str = "lock";

/// The setting of `nix-cache` that holds its loopback port, which the command gives the
/// components of its kernel.
const PORT: &str = "port";

/// How long each host is given to answer which declaration it keeps.
const ASKED: Duration = Duration::from_secs(10);

/// How long the log is read again while it does not answer.
const REACH: Duration = Duration::from_secs(30);

/// The locket's files, opened, and the locket the command acts on.
pub(crate) struct Opened {
    /// The locket's directory and its files.
    pub(crate) directory: Directory,
    /// The locket.
    pub(crate) locket: manifest::Locket,
}

impl Opened {
    /// Returns the locket's seed, which `root` derives by its name.
    pub(crate) fn seed(&self, root: &Seed<Root>) -> Seed<Locket> {
        root.child(&self.locket.name)
    }
}

/// What the operator's kernel reaches a locket by: the locket's name, by which the key derives the
/// locket's seed; its relay, which the kernel's endpoint homes on beside iroh's; and the hosts it
/// asks for the declaration each keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reach {
    /// The locket's name.
    pub(crate) locket: Name,
    /// The locket's relay; `None` for iroh's alone.
    pub(crate) relay: Option<RelayUrl>,
    /// The hosts asked for the declaration each keeps.
    pub(crate) hosts: Vec<Name>,
}

impl Reach {
    /// Returns the locket's seed, which `root` derives by its name.
    pub(crate) fn seed(&self, root: &Seed<Root>) -> Seed<Locket> {
        root.child(&self.locket)
    }
}

impl From<&manifest::Locket> for Reach {
    /// Returns how the locket's files reach it: asking each host they state, in their order.
    fn from(locket: &manifest::Locket) -> Reach {
        Reach {
            locket: locket.name.clone(),
            relay: locket.relay.clone(),
            hosts: locket.hosts.keys().cloned().collect(),
        }
    }
}

impl From<Membership> for Reach {
    /// Returns how a host of the locket reaches it by its membership: asking itself.
    fn from(membership: Membership) -> Reach {
        Reach {
            locket: membership.locket,
            relay: membership.relay,
            hosts: vec![membership.host],
        }
    }
}

/// The declaration the hosts run, as the log holds it.
#[derive(Debug, Clone)]
pub(crate) struct Running {
    /// The declaration.
    pub(crate) declaration: Declaration,
    /// Its event's offset; `None` where the log holds none and the kernel keeps it.
    offset: Option<Offset>,
}

/// The operator's kernel, started, and the declaration it found running.
pub(crate) struct Started {
    /// The key.
    pub(crate) root: Seed<Root>,
    /// The kernel.
    pub(crate) kernel: Kernel,
    /// The declaration running; `None` before the locket's first deploy.
    pub(crate) running: Option<Running>,
    /// Each host that answered which declaration it keeps, with that declaration's serial; `None`
    /// where it keeps none the locket's key signed.
    pub(crate) kept: BTreeMap<Name, Option<u64>>,
}

impl Command {
    /// Reads the locket's directory, the command's or the nearest above it that holds a locket's
    /// files, and the locket the command names in it.
    pub(crate) fn open(&self) -> Result<Opened> {
        let path = self.directory.path();
        let directory = Directory::read(Directory::nearest(path).unwrap_or(path))?;
        let locket = directory
            .files
            .locket(self.locket.as_ref())
            .map_err(Refusal::Manifest)?
            .clone();
        Ok(Opened { directory, locket })
    }

    /// Returns what the command reaches the locket it names by: where `-C` names the locket's
    /// files, the files; else this machine's membership, as the host's system installs it at
    /// [`Membership::PATH`] under the kernel's root.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Command::open`] where `-C` names the files; else
    /// [`Refusal::Unfound`] where this machine is no host of a locket, [`Refusal::Foreign`] where
    /// the command names another locket, and the errors of [`Command::membership`].
    pub(crate) fn reach(&self) -> Result<Reach> {
        if let Within::Named(_) = self.directory {
            return Ok(Reach::from(&self.open()?.locket));
        }
        let membership = self.membership()?.ok_or(Refusal::Unfound)?;
        match &self.locket {
            Some(named) if *named != membership.locket => Err(Refusal::Foreign {
                named: named.clone(),
                member: membership.locket,
            }
            .into()),
            _ => Ok(membership.into()),
        }
    }

    /// Returns the membership of this machine, a host of a locket, which its system installs at
    /// [`Membership::PATH`] under the kernel's root; `None` where the machine is no host.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Manifest`] where the membership does not parse, and an error where it
    /// does not read.
    fn membership(&self) -> Result<Option<Membership>> {
        let relative = Path::new(Membership::PATH)
            .strip_prefix("/")
            .expect("the membership's path is absolute");
        let path = self.directories.root.join(relative);
        let text = identity::file::optional(std::fs::read_to_string(&path))
            .with_context(|| format!("failed to read `{}`", path.display()))?;
        let Some(text) = text else {
            return Ok(None);
        };
        Ok(Some(text.parse().map_err(Refusal::Manifest)?))
    }

    /// Starts the operator's kernel of the locket `reach` reaches, running `components`, its
    /// store kept in `store`, and finds the declaration running.
    ///
    /// # Errors
    ///
    /// Returns the errors of the endpoint and the kernel, and [`running`]'s.
    pub(crate) async fn start(
        self,
        reach: Reach,
        components: BTreeMap<Name, Component>,
        store: Store,
    ) -> Result<Started> {
        let Command {
            root,
            release,
            directories,
            operator,
            ..
        } = self;
        let kernel = start(
            &root,
            &reach,
            operator,
            directories,
            match store {
                Store::Memory => None,
                Store::Disk => Some(&release),
            },
            components,
        )
        .await?;
        let (running, kept) = running(&kernel, &reach.hosts, &reach.seed(&root).id()).await?;
        Ok(Started {
            root,
            kernel,
            running,
            kept,
        })
    }

    /// Returns what the release's components state, what exists before anything is evaluated,
    /// and the declaration `opened`'s files state with nothing evaluated, which names the
    /// components the operator's kernel runs.
    ///
    /// # Errors
    ///
    /// Returns the errors of the release and of the sealed tokens, and a [`Refusal`] of the
    /// files.
    pub(crate) fn before(
        &self,
        opened: &Opened,
    ) -> Result<(BTreeMap<Name, Stated>, Exists, Declared)> {
        let stated = self.release.stated()?;
        let given = given(
            &self.directories.root,
            &opened.directory.path,
            &self.release.images,
            loopback()?,
        )?;
        let exists = Exists {
            tokens: opened.directory.tokens(&self.root)?,
            given,
            ..keys(&self.root, &opened.locket)
        };
        let none = Evaluated {
            hosts: Vec::new(),
            apps: Vec::new(),
        };
        let first = declare(opened, &stated, &none, &exists)?;
        Ok((stated, exists, first))
    }

    /// Deploys the locket's files: states the declaration, shows what changes, and on consent
    /// makes it so and follows every host to it, writing what a person reads to `out`.
    ///
    /// # Errors
    ///
    /// Returns a [`Refusal`] before anything outside the locket changes, and the errors of the
    /// kernel, the log and `out`.
    pub async fn deploy(self, options: Options, out: &mut (dyn Write + Send)) -> Result<Exit> {
        let opened = self.open()?;
        let (stated, exists, first) = self.before(&opened)?;
        let _held = lock(&self.directories, &opened.locket.name)?;
        let command = first.command.clone();
        let machine = self.machine.clone();
        let Started {
            root,
            kernel,
            running,
            kept,
            ..
        } = self
            .start(Reach::from(&opened.locket), first.command, Store::Disk)
            .await?;
        Deploy {
            root: &root,
            opened: &opened,
            stated: &stated,
            exists,
            command: &command,
            kernel: &kernel,
            machine: &machine,
            out,
        }
        .run(options, running, &kept)
        .await
    }
}

/// Starts the operator's kernel of the locket `reach` reaches, made by `operator` under `root`
/// in `directories`, its state that of the locket's name, running `components`: with `release`
/// as its release and its store on disk where it is given ([`Store::Disk`]), and else with no
/// release and its store in memory ([`Store::Memory`]).
pub(crate) async fn start(
    root: &Seed<Root>,
    reach: &Reach,
    operator: Operator,
    directories: Directories,
    release: Option<&Release>,
    components: BTreeMap<Name, Component>,
) -> Result<Kernel> {
    let builder = builder(root, reach, operator, directories, components).await?;
    let builder = match release {
        Some(release) => builder.release(&release.components),
        None => builder.room(kernel::Room::Memory(0)),
    };
    builder.start().await.context("failed to start the kernel")
}

/// Returns the builder of the operator's kernel of the locket `reach` reaches, made by `operator`
/// under `root` in `directories`, its state that of the locket's name, running `components`.
pub(crate) async fn builder(
    root: &Seed<Root>,
    reach: &Reach,
    operator: Operator,
    directories: Directories,
    components: BTreeMap<Name, Component>,
) -> Result<kernel::Builder> {
    let name = reach.locket.clone();
    let directories = Directories {
        root: directories.root,
        state: directories.state.join(name.as_str()),
    };
    let relay = reach.relay.clone();
    operator(name, reach.seed(root), relay, components, directories)
        .await
        .context("failed to bind the endpoint")
}

/// Takes the lock of the state of `locket` under `directories`, which a command that keeps its
/// store on disk holds while it runs; returns the file, which holds the lock until it is dropped.
///
/// # Errors
///
/// Returns [`Refusal::Locked`] where another command holds it, and an error where the file does
/// not open.
pub(crate) fn lock(directories: &Directories, locket: &Name) -> Result<std::fs::File> {
    let state = directories.state.join(locket.as_str());
    std::fs::create_dir_all(&state)
        .with_context(|| format!("failed to create `{}`", state.display()))?;
    let path = state.join(LOCK);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("failed to open `{}`", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(Refusal::Locked(locket.clone()).into()),
        Err(std::fs::TryLockError::Error(error)) => {
            Err(anyhow!(error).context(format!("failed to lock `{}`", path.display())))
        }
    }
}

/// Returns the declaration the hosts run, and the serial of the one each host that answers keeps:
/// each of `hosts` is asked, at once, for the one it keeps, and the newest the locket whose
/// id is `id` signed is handed to `kernel`; then the running one is the log's newest, or else the
/// one the kernel keeps. `None` where the kernel keeps none: the locket's first deploy.
///
/// # Errors
///
/// Returns [`Refusal::Unreachable`] where the kernel keeps a declaration and the log does not
/// answer, and the kernel's refusal of the declaration a host keeps.
pub(crate) async fn running(
    kernel: &Kernel,
    hosts: &[Name],
    id: &Id<Locket>,
) -> Result<(Option<Running>, BTreeMap<Name, Option<u64>>)> {
    let component = Name::from_static(native::KERNEL);
    let asked = hosts.iter().map(|host| {
        let component = &component;
        async move {
            let asked = kernel.request(component, Some(host), component, Kept);
            let answered = tokio::time::timeout(ASKED, asked).await;
            Some((host.clone(), answered.ok()?.ok()?.value))
        }
    });
    let answers: Vec<(Name, Option<Signed>)> = futures::future::join_all(asked)
        .await
        .into_iter()
        .flatten()
        .collect();
    let serials = answers
        .iter()
        .map(|(host, signed)| {
            let serial = signed.as_ref().and_then(|signed| signed.open(id).ok());
            (host.clone(), serial.map(|declaration| declaration.serial))
        })
        .collect();
    let answered = answers.into_iter().filter_map(|(_, signed)| signed);
    if let Some((signed, declaration)) = kept(answered, id) {
        let held = kernel.declaration().map(|held| held.serial);
        if held.is_none_or(|held| held < declaration.serial) {
            kernel
                .declare(signed)
                .map_err(|error| anyhow!(error).context("the kernel refused the declaration"))?;
        }
    }
    let Some(kept) = kernel.declaration() else {
        return Ok((None, serials));
    };
    let declarations = kernel.log().topic::<Signed>();
    let published = send::reached(REACH, || declarations.newest())
        .await
        .map_err(Refusal::Unreachable)?;
    let running = match published.and_then(|event| Some((event.offset, event.value?))) {
        Some((offset, signed)) => Running {
            declaration: signed.open(id).unwrap_or_else(|_| (*kept).clone()),
            offset: Some(offset),
        },
        None => Running {
            declaration: (*kept).clone(),
            offset: None,
        },
    };
    Ok((Some(running), serials))
}

/// Returns the newest of `answers` the locket whose id is `id` signed, with what it declares.
fn kept(
    answers: impl IntoIterator<Item = Signed>,
    id: &Id<Locket>,
) -> Option<(Signed, Declaration)> {
    answers
        .into_iter()
        .filter_map(|signed| {
            let declaration = signed.open(id).ok()?;
            Some((signed, declaration))
        })
        .max_by_key(|(_, declaration)| declaration.serial)
}

/// Returns what the key derives of `locket`'s hosts: each one's credential on the locket's relay.
fn keys(root: &Seed<Root>, locket: &manifest::Locket) -> Exists {
    let mut exists = Exists::default();
    for host in locket.hosts.keys() {
        let names = Names {
            locket: locket.name.clone(),
            host: host.clone(),
        };
        let credential = Credential::new(root, names, locket.relay.clone());
        exists
            .credentials
            .insert(host.clone(), credential.to_bytes().to_vec());
    }
    exists
}

/// Returns the settings the command gives the components of its kernel: the locket's directory
/// `directory` and the release's `images`, each as a grant under the kernel's `root` names it,
/// and the cache's loopback `port`.
///
/// # Errors
///
/// Returns [`Refusal::Outside`] for a directory not under `root`.
fn given(
    root: &Path,
    directory: &Path,
    images: &Path,
    port: u16,
) -> Result<BTreeMap<String, String>, Refusal> {
    Ok(BTreeMap::from([
        (setting::DIRECTORY.to_owned(), granted(root, directory)?),
        (setting::IMAGES.to_owned(), granted(root, images)?),
        (PORT.to_owned(), port.to_string()),
    ]))
}

/// Returns `path` as a `filesystem` grant names it: absolute, under the kernel's `root`.
fn granted(root: &Path, path: &Path) -> Result<String, Refusal> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Refusal::Outside(path.to_owned()))?;
    Ok(Path::new("/").join(relative).display().to_string())
}

/// Returns a port of loopback no socket holds now.
fn loopback() -> Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .context("failed to find a free port of loopback")?;
    Ok(listener.local_addr()?.port())
}

/// Returns the declaration `opened`'s files state, with `stated`, what the release's components
/// state, `evaluated` and `exists`.
fn declare(
    opened: &Opened,
    stated: &BTreeMap<Name, Stated>,
    evaluated: &Evaluated,
    exists: &Exists,
) -> Result<Declared, Refusal> {
    manifest::declare(
        &opened.directory.files,
        &opened.locket,
        stated,
        evaluated,
        exists,
    )
    .map_err(Refusal::Manifest)
}

/// Returns each component of `command` whose world exports `interface`.
fn exporters<'a>(command: &'a BTreeMap<Name, Component>, interface: &str) -> Vec<&'a Name> {
    let exports = |component: &Component| component.world.exports.iter().any(|e| e == interface);
    command
        .iter()
        .filter(|(_, component)| exports(component))
        .map(|(name, _)| name)
        .collect()
}

/// Returns the one component of `command` whose world exports `interface`.
///
/// # Errors
///
/// Returns [`Refusal::Unexported`] where none or several do.
fn exporter<'a>(
    command: &'a BTreeMap<Name, Component>,
    interface: &'static str,
) -> Result<&'a Name, Refusal> {
    match exporters(command, interface)[..] {
        [one] => Ok(one),
        _ => Err(Refusal::Unexported(interface)),
    }
}

/// Returns each host of `locket` that `evaluated` holds, with what nix states of it.
fn evaluations<'a>(opened: &Opened, evaluated: &'a Evaluated) -> Vec<(Name, &'a deploy::Host)> {
    let files = &opened.directory.files;
    let locket = &opened.locket;
    locket
        .hosts
        .keys()
        .filter_map(|host| {
            let configuration = files.configuration(&locket.name, host);
            let (_, evaluation) = evaluated
                .hosts
                .iter()
                .find(|(name, _)| *name == configuration)?;
            Some((host.clone(), evaluation))
        })
        .collect()
}

/// Returns each derivation `evaluated` holds, by what it is the derivation of: each host's
/// system, and each app.
fn derivations(opened: &Opened, evaluated: &Evaluated) -> Vec<(String, deploy::Derivation)> {
    let systems = evaluations(opened, evaluated)
        .into_iter()
        .map(|(host, of)| (format!("system of {host}"), of.system.clone()));
    let apps = evaluated
        .apps
        .iter()
        .map(|(name, app)| (format!("app {name}"), app.derivation.clone()));
    systems.chain(apps).collect()
}

/// Returns whether `runs` holds `path` built.
fn built(runs: &BTreeMap<String, Run>, path: &str) -> bool {
    runs.get(path)
        .is_some_and(|run| matches!(run.state, State::Built { .. }))
}

/// Returns the system the declaration `held` names of each host.
fn held_systems(held: Option<&Declaration>) -> BTreeMap<Name, StorePath> {
    let hosts = held.into_iter().flat_map(|held| &held.hosts);
    hosts
        .filter_map(|(name, host)| Some((name.clone(), host.system.clone()?)))
        .collect()
}

/// Returns the system of each host `evaluated` holds that `runs` holds built: its derivation's
/// first output.
fn built_systems(
    opened: &Opened,
    evaluated: &Evaluated,
    runs: &BTreeMap<String, Run>,
) -> BTreeMap<Name, StorePath> {
    let output = |path: &str| match &runs.get(path)?.state {
        State::Built { outputs, .. } => outputs.first().cloned(),
        _ => None,
    };
    let systems = evaluations(opened, evaluated)
        .into_iter()
        .filter_map(|(host, of)| Some((host, output(&of.system.path)?)));
    systems.collect()
}

/// Returns `exists` with each app `evaluated` holds that `runs` holds built, by its build's
/// output.
fn with_apps(mut exists: Exists, evaluated: &Evaluated, runs: &BTreeMap<String, Run>) -> Exists {
    for (name, app) in &evaluated.apps {
        let Ok(name) = name.parse::<Name>() else {
            continue;
        };
        if let Some(Run {
            state: State::Built { outputs, .. },
            ..
        }) = runs.get(&app.derivation.path)
            && let Some(output) = outputs.first()
        {
            exists.apps.insert(name, output.clone());
        }
    }
    exists
}

/// Checks that `exists` holds a system for each host and an output for each app of `evaluated`:
/// every derivation is built.
///
/// # Errors
///
/// Returns [`Refusal::Unbuilt`], naming each that is not.
fn check(opened: &Opened, evaluated: &Evaluated, exists: &Exists) -> Result<(), Refusal> {
    let systems = evaluations(opened, evaluated)
        .into_iter()
        .filter(|(host, _)| !exists.systems.contains_key(host))
        .map(|(host, _)| format!("system of {host}"));
    let apps = evaluated
        .apps
        .iter()
        .filter(|(name, _)| {
            name.parse::<Name>()
                .map_or(true, |name| !exists.apps.contains_key(&name))
        })
        .map(|(name, _)| format!("app {name}"));
    let unbuilt: Vec<String> = systems.chain(apps).collect();
    if unbuilt.is_empty() {
        Ok(())
    } else {
        Err(Refusal::Unbuilt(unbuilt))
    }
}

/// Returns whether `a` and `b` state the same, whatever their serials.
fn same(a: &Declaration, b: &Declaration) -> bool {
    Declaration {
        serial: b.serial,
        ..a.clone()
    } == *b
}

/// Returns the hosts of `declaration` that have not answered, in `kept`, that they keep its
/// serial: those it is handed to. A host that keeps none, keeps an older one, did not answer, or
/// whose machine was made since it was asked is among them.
fn behind(declaration: &Declaration, kept: &BTreeMap<Name, Option<u64>>) -> Vec<Name> {
    let current = |host: &Name| kept.get(host).copied().flatten() == Some(declaration.serial);
    let hosts = declaration.hosts.keys();
    hosts.filter(|host| !current(host)).cloned().collect()
}

/// A provider's account, as the command asks it: the vendor's component, and the account.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Asked {
    /// The vendor, whose provider is the component of its name.
    pub(crate) provider: Name,
    /// The account, with its file's text.
    pub(crate) account: providers::Account,
}

impl std::fmt::Display for Asked {
    /// Writes the vendor and the account: `cloudflare example.org`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.provider, self.account.name)
    }
}

/// Returns each account of `accounts`, each vendor's files by account, whose vendor's component
/// of `command` exports `interface`, with its file's text.
pub(crate) fn accounts(
    command: &BTreeMap<Name, Component>,
    accounts: &BTreeMap<Name, BTreeMap<String, String>>,
    interface: &str,
) -> Vec<Asked> {
    let exporting: BTreeSet<&Name> = exporters(command, interface).into_iter().collect();
    accounts
        .iter()
        .filter(|(vendor, _)| exporting.contains(vendor))
        .flat_map(|(vendor, files)| {
            files.iter().map(|(name, file)| Asked {
                provider: vendor.clone(),
                account: providers::Account {
                    name: name.clone(),
                    file: file.clone(),
                },
            })
        })
        .collect()
}

/// An account's plan of what is stated of it, or why its provider answered none.
struct Planned<S> {
    asked: Asked,
    stated: S,
    plan: schema::Result<Vec<Change>>,
}

/// A deploy under way.
struct Deploy<'a> {
    root: &'a Seed<Root>,
    opened: &'a Opened,
    stated: &'a BTreeMap<Name, Stated>,
    /// What exists before anything is evaluated: the keys, the release and what the command
    /// gives.
    exists: Exists,
    /// The components the operator's kernel runs.
    command: &'a BTreeMap<Name, Component>,
    kernel: &'a Kernel,
    /// The machine the command runs on.
    machine: &'a Machine,
    out: &'a mut (dyn Write + Send),
}

impl Deploy<'_> {
    /// Writes `lines` to the output.
    fn show(&mut self, lines: impl IntoIterator<Item = Line>) -> Result<()> {
        for line in lines {
            writeln!(self.out, "{line}")?;
        }
        Ok(())
    }

    /// Writes that the provider of `asked` failed to answer, and why.
    fn failed(&mut self, asked: &Asked, error: &schema::Error) -> Result<()> {
        self.show([Line::new(Mark::Failed, format!("{asked}: {error}"))])
    }

    /// Returns the declaration the files state with `evaluated` and `exists`.
    fn declare(&self, evaluated: &Evaluated, exists: &Exists) -> Result<Declared, Refusal> {
        declare(self.opened, self.stated, evaluated, exists)
    }

    /// Returns the answer of the provider of `asked` to `request`: of the component of the
    /// command's own kernel, or else of the one on the host its account names.
    async fn ask<R: Request + Clone>(
        &self,
        asked: &Asked,
        request: &R,
    ) -> schema::Result<R::Response> {
        let host = if self.command.contains_key(&asked.provider) {
            None
        } else {
            asked.account.name.parse::<Name>().ok()
        };
        send::request(self.kernel, host.as_ref(), &asked.provider, request, ASK).await
    }

    /// Returns the plan of each account of `stated` of what is stated of it.
    async fn plan<S>(&self, stated: Vec<(Asked, S)>) -> Vec<Planned<S>>
    where
        Plan<S>: Request<Response = Vec<Change>> + Clone,
    {
        let mut plans = Vec::with_capacity(stated.len());
        for (asked, stated) in stated {
            let request = Plan {
                account: asked.account.clone(),
                stated,
            };
            let plan = self.ask(&asked, &request).await;
            plans.push(Planned {
                asked,
                stated: request.stated,
                plan,
            });
        }
        plans
    }

    /// Returns each account of a machine provider, with the machines `declared` states of it:
    /// each account of each vendor whose component of the command exports
    /// `locket:machine/provider`, and each account `declared` names.
    fn machines(&self, declared: &Declared) -> Vec<(Asked, Vec<machine::Machine>)> {
        let files = &self.opened.directory.files.accounts;
        let listed = accounts(self.command, files, MACHINE).into_iter();
        let mut stated: BTreeMap<Asked, Vec<machine::Machine>> =
            listed.map(|asked| (asked, Vec::new())).collect();
        for (provider, held) in &declared.machines {
            for (account, machines) in held {
                let file = (files.get(provider).and_then(|files| files.get(account))).cloned();
                let asked = Asked {
                    provider: provider.clone(),
                    account: providers::Account {
                        name: account.clone(),
                        file: file.unwrap_or_default(),
                    },
                };
                stated
                    .entry(asked)
                    .or_default()
                    .extend(machines.iter().cloned());
            }
        }
        stated.into_iter().collect()
    }

    /// Returns each zone of `addressed` with the records it holds for it.
    fn records(&self, addressed: &manifest::Addressed) -> Vec<(Asked, Vec<dns::Record>)> {
        let files = &self.opened.directory.files.accounts;
        let zones = addressed.records.iter().flat_map(|(provider, zones)| {
            zones.iter().map(move |(zone, records)| {
                let file = (files.get(provider).and_then(|files| files.get(zone))).cloned();
                let asked = Asked {
                    provider: provider.clone(),
                    account: providers::Account {
                        name: zone.clone(),
                        file: file.unwrap_or_default(),
                    },
                };
                (asked, records.clone())
            })
        });
        zones.collect()
    }

    /// Returns the addresses of each host whose machine the account of one of `asked` lists, and
    /// each account whose list failed, with why.
    async fn listed<'a>(
        &self,
        asked: impl Iterator<Item = &'a Asked>,
    ) -> (BTreeMap<Name, Vec<String>>, Vec<(Asked, schema::Error)>) {
        let mut addresses = BTreeMap::new();
        let mut unlisted = Vec::new();
        for asked in asked {
            let request = machine::Machines {
                account: asked.account.clone(),
            };
            match self.ask(asked, &request).await {
                Ok(machines) => {
                    let held = machines.into_iter().filter_map(|machine| {
                        Some((machine.host.parse().ok()?, machine.addresses))
                    });
                    addresses.extend(held);
                }
                Err(error) => unlisted.push((asked.clone(), error)),
            }
        }
        (addresses, unlisted)
    }

    /// Shows each plan of `plans`; returns whether one changes something, and whether one
    /// failed.
    fn plans<S>(&mut self, plans: &[Planned<S>]) -> Result<(bool, bool)> {
        let (mut planned, mut failed) = (false, false);
        for Planned { asked, plan, .. } in plans {
            match plan {
                Ok(changes) => {
                    planned |= !changes.is_empty();
                    self.show(render::plan(&asked.to_string(), changes))?;
                }
                Err(error) => {
                    failed = true;
                    self.failed(asked, error)?;
                }
            }
        }
        Ok((planned, failed))
    }

    /// Has the provider of each account of `plans` plan it again and make the changes of its
    /// plan, showing the outcome of each; returns whether each was made.
    async fn apply<S: Clone>(&mut self, plans: &[Planned<S>]) -> Result<bool>
    where
        Apply<S>: Request<Response = Vec<Outcome>> + Clone,
    {
        let mut made = true;
        for Planned {
            asked,
            stated,
            plan,
        } in plans
        {
            let Some(changes) = plan.as_ref().ok().filter(|changes| !changes.is_empty()) else {
                continue;
            };
            let request = Apply {
                account: asked.account.clone(),
                stated: stated.clone(),
                consented: changes.clone(),
            };
            match self.ask(asked, &request).await {
                Ok(outcomes) => {
                    made &= outcomes.iter().all(render::made);
                    let label = asked.to_string();
                    let lines = outcomes
                        .iter()
                        .map(|outcome| render::outcome(&label, outcome));
                    self.show(lines.collect::<Vec<_>>())?;
                }
                Err(error) => {
                    made = false;
                    self.failed(asked, &error)?;
                }
            }
        }
        Ok(made)
    }

    /// Returns the newest run of each of `derivations` the log holds, by its path: the table of
    /// `locket:run`, read once.
    async fn runs(
        &self,
        derivations: &[(String, deploy::Derivation)],
    ) -> Result<BTreeMap<String, Run>> {
        let table = self.runs_table().await?;
        Ok(runs_of(&table.borrow(), derivations))
    }

    /// Reads the table of `locket:run`, kept current.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Unreachable`] where the log does not answer within [`REACH`].
    async fn runs_table(&self) -> Result<watch::Receiver<Table<Run>>> {
        let topic = self.kernel.log().topic::<Run>();
        let table = send::reached(REACH, || topic.table())
            .await
            .map_err(Refusal::Unreachable)?;
        Ok(table)
    }

    /// Hands each of `hosts` the signed declaration `signed`, at once; returns whether each of
    /// them whose machine this deploy made, which `making` names, took it.
    ///
    /// A host whose machine this deploy made is tried until [`QUIET`] has passed: its machine
    /// starts as the deploy goes on. Any other is tried once, for [`ASKED`]; one that cannot be
    /// reached takes the declaration from the log.
    async fn hand(
        &mut self,
        hosts: &[Name],
        making: &BTreeSet<Name>,
        signed: &Signed,
    ) -> Result<bool> {
        let component = Name::from_static(native::KERNEL);
        let kernel = self.kernel;
        let handed = hosts.iter().map(|host| {
            let request = Declare(signed.clone());
            let component = &component;
            async move {
                if !making.contains(host) {
                    let once = kernel.request(component, Some(host), component, request);
                    let _reached = tokio::time::timeout(ASKED, once).await;
                    return (host, Ok(()));
                }
                let handed = send::request(kernel, Some(host), component, &request, QUIET).await;
                (host, handed)
            }
        });
        let lines: Vec<Line> = futures::future::join_all(handed)
            .await
            .into_iter()
            .filter_map(|(host, handed)| {
                let error = handed.err()?;
                Some(Line::new(
                    Mark::Failed,
                    format!("{host}: not handed the declaration: {error}"),
                ))
            })
            .collect();
        let all = lines.is_empty();
        self.show(lines)?;
        Ok(all)
    }

    /// Keeps the signed declaration `declaration`, and publishes it after the event at `after`.
    async fn publish(&self, declaration: &Declaration, after: Option<Offset>) -> Result<Running> {
        let signed = Signed::sign(declaration, &self.opened.seed(self.root));
        self.kernel
            .declare(signed.clone())
            .map_err(|error| anyhow!(error).context("the kernel refused the declaration"))?;
        let offset = publish(self.kernel.log(), &signed, after).await?;
        Ok(Running {
            declaration: declaration.clone(),
            offset: Some(offset),
        })
    }

    /// Runs the deploy from the declaration `running`, which the hosts run.
    async fn run(
        mut self,
        options: Options,
        running: Option<Running>,
        kept: &BTreeMap<Name, Option<u64>>,
    ) -> Result<Exit> {
        let serial = running
            .as_ref()
            .map_or(1, |running| running.declaration.serial + 1);
        let held = running.as_ref().map(|running| &running.declaration);
        let (opened, stated, kernel, machine) =
            (self.opened, self.stated, self.kernel, self.machine);
        let (files, locket) = (&opened.directory.files, &opened.locket);
        let evaluator = exporter(self.command, DEPLOY)?.clone();
        let evaluation = manifest::evaluation(files, locket).map_err(Refusal::Manifest)?;
        let evaluated = send::request(kernel, None, &evaluator, &evaluation, ASK)
            .await
            .map_err(|error| match error {
                schema::Error::Reject(reason) => anyhow!(Refusal::Evaluation(reason)),
                retry => anyhow!(retry).context("`deploy` does not answer"),
            })?;
        let (secrets, _) =
            manifest::secrets(files, locket, stated, &evaluated).map_err(Refusal::Manifest)?;
        let seed = opened.seed(self.root);
        let sealed = opened.directory.sealed(self.root, &seed, &secrets)?;
        let derivations = derivations(opened, &evaluated);
        let mut runs = BTreeMap::new();
        let mut reported = BTreeSet::new();
        if held.is_some() {
            runs = self.runs(&derivations).await?;
            reported = send::reached(REACH, || darwin::reported(kernel.log(), machine))
                .await
                .map_err(Refusal::Unreachable)?;
        }
        let brought = darwin::brought_in(locket, machine, &reported)?
            .and_then(|host| {
                (evaluations(opened, &evaluated).into_iter()).find(|(name, _)| name == host)
            })
            .map(|(host, of)| (host, of.system.clone()));
        let before = Exists {
            serial,
            systems: held_systems(held),
            sealed,
            ..with_apps(self.exists.clone(), &evaluated, &runs)
        };
        let declared = self.declare(&evaluated, &before)?;
        let unbuilt: Vec<(String, deploy::Derivation)> = derivations
            .into_iter()
            .filter(|(_, derivation)| !built(&runs, &derivation.path))
            .collect();
        let machines = self.plan(self.machines(&declared)).await;
        // A name's address is its machine's: a machine's plan that failed is shown, and the
        // deploy ends there.
        if machines.iter().any(|planned| planned.plan.is_err()) {
            self.plans(&machines)?;
            return Ok(Exit::Failed);
        }
        let making: BTreeSet<Name> = machines
            .iter()
            .filter_map(|planned| planned.plan.as_ref().ok())
            .flatten()
            .filter_map(|change| match change {
                Change::Create(made) | Change::Replace(Update { to: made, .. }) => {
                    made.name.parse().ok()
                }
                Change::Update(_) | Change::Delete(_) => None,
            })
            .collect();
        let (addresses, unlisted) = self
            .listed(machines.iter().map(|planned| &planned.asked))
            .await;
        let addressed = manifest::records(files, locket, stated, &evaluated, &addresses, &making)
            .map_err(Refusal::Manifest)?;
        let records = self.plan(self.records(&addressed)).await;
        let accounted = accounts(self.command, &files.accounts, ACCOUNT);
        let accounts = self
            .plan(accounted.into_iter().map(|asked| (asked, ())).collect())
            .await;
        let changed = !held.is_some_and(|held| same(held, &declared.declaration));
        self.show(declared.notes.iter().map(render::note))?;
        self.show(render::changes(held, &declared.declaration))?;
        self.show(render::grants(held, &declared.declaration))?;
        let mut failed = !unlisted.is_empty();
        for (asked, error) in &unlisted {
            self.failed(asked, error)?;
        }
        let (machined, unplanned) = self.plans(&machines)?;
        let (recorded, unrecorded) = self.plans(&records)?;
        let (accounted, unaccounted) = self.plans(&accounts)?;
        failed |= unplanned || unrecorded || unaccounted;
        self.show(addressed.pending.iter().map(render::pending))?;
        self.show(render::builds(&unbuilt))?;
        self.show(brought.iter().map(|(host, _)| darwin::planned(host)))?;
        if options.diff || failed {
            return Ok(if failed {
                Exit::Failed
            } else {
                Exit::Converged
            });
        }
        let planned = machined || recorded || accounted || !addressed.pending.is_empty();
        if (changed || planned || !unbuilt.is_empty() || brought.is_some())
            && !options.yes
            && !ask("make these changes?").await?
        {
            return Err(Refusal::Cancelled.into());
        }
        if let Some((host, derivation)) = &brought {
            self.show([darwin::bringing(host)])?;
            let credential = (self.exists.credentials.get(host))
                .expect("the key derives the credential of each host of the files");
            let system = darwin::bring_in(&*machine.proc, derivation, credential).await;
            self.show([darwin::brought(host, &system)])?;
            if system.is_err() {
                return Ok(Exit::Failed);
            }
        }
        if !self.apply(&machines).await? {
            return Ok(Exit::Failed);
        }
        let records = if addressed.pending.is_empty() {
            records
        } else {
            let listed = machines.iter().map(|planned| &planned.asked);
            let (addresses, _) = self.listed(listed).await;
            let addressed = manifest::records(
                files,
                locket,
                stated,
                &evaluated,
                &addresses,
                &BTreeSet::new(),
            )
            .map_err(Refusal::Manifest)?;
            let records = self.plan(self.records(&addressed)).await;
            if self.plans(&records)?.1 {
                return Ok(Exit::Failed);
            }
            records
        };
        if !self.apply(&records).await? || !self.apply(&accounts).await? {
            return Ok(Exit::Failed);
        }
        let handed = match &running {
            Some(running) if !changed => &running.declaration,
            _ => &declared.declaration,
        };
        let signed = Signed::sign(handed, &seed);
        let behind = behind(handed, kept);
        let unfinished = !self.hand(&behind, &making, &signed).await?;
        let mut current = match running {
            Some(running) if !changed => running,
            running => {
                let after = running.and_then(|running| running.offset);
                self.publish(&declared.declaration, after).await?
            }
        };
        if !unbuilt.is_empty() {
            let derivations = unbuilt
                .iter()
                .map(|(_, derivation)| derivation.clone())
                .collect();
            send::request(kernel, None, &evaluator, &Build { derivations }, ASK)
                .await
                .map_err(|error| anyhow!(error))
                .context("`deploy` did not publish the build")?;
            match self.build(&unbuilt).await? {
                Ok(done) => runs.extend(done),
                Err(exit) => return Ok(exit),
            }
        }
        let after = Exists {
            serial: current.declaration.serial + 1,
            systems: built_systems(opened, &evaluated, &runs),
            ..with_apps(before.clone(), &evaluated, &runs)
        };
        check(opened, &evaluated, &after)?;
        let last = self.declare(&evaluated, &after)?;
        if !same(&current.declaration, &last.declaration) {
            current = self.publish(&last.declaration, current.offset).await?;
        }
        let exit = follow::follow(kernel.log(), &current.declaration, self.out).await?;
        Ok(match exit {
            Exit::Converged if unfinished => Exit::Unfinished,
            exit => exit,
        })
    }

    /// Waits for the runs of `unbuilt`, showing each as it changes: each run built, or the exit
    /// of a build that failed or did not move for [`QUIET`].
    async fn build(
        &mut self,
        unbuilt: &[(String, deploy::Derivation)],
    ) -> Result<Result<BTreeMap<String, Run>, Exit>> {
        let mut shown: BTreeMap<String, Line> = BTreeMap::new();
        let mut table = self.runs_table().await?;
        let mut quiet = Instant::now() + QUIET;
        loop {
            let runs = runs_of(&table.borrow_and_update(), unbuilt);
            let mut done = 0;
            for (of, derivation) in unbuilt {
                let line = match runs.get(&derivation.path).map(|run| &run.state) {
                    None => Line::new(Mark::Working, format!("build {of}: waiting for a builder")),
                    Some(State::Building { host, built, .. }) => Line::new(
                        Mark::Working,
                        format!("build {of}: on {host}, {built} built"),
                    ),
                    Some(State::Built { .. }) => {
                        done += 1;
                        Line::new(Mark::Done, format!("build {of}: built"))
                    }
                    Some(State::Failed { host, reason }) => {
                        self.show([Line::new(
                            Mark::Failed,
                            format!("build {of}: failed on {host}: {reason}"),
                        )])?;
                        return Ok(Err(Exit::Failed));
                    }
                };
                if shown.get(&derivation.path) != Some(&line) {
                    self.show([line.clone()])?;
                    shown.insert(derivation.path.clone(), line);
                    quiet = Instant::now() + QUIET;
                }
            }
            if done == unbuilt.len() {
                return Ok(Ok(runs));
            }
            tokio::select! {
                changed = table.changed() => {
                    if changed.is_err() {
                        table = self.runs_table().await?;
                    }
                }
                () = tokio::time::sleep_until(quiet) => return Ok(Err(Exit::Unfinished)),
            }
        }
    }
}

/// Returns the run of each of `derivations` that `table` holds, by the derivation's path.
fn runs_of(
    table: &Table<Run>,
    derivations: &[(String, deploy::Derivation)],
) -> BTreeMap<String, Run> {
    let runs = derivations.iter().filter_map(|(_, derivation)| {
        let run = table.get(&derivation.path)?.value.clone()?;
        Some((derivation.path.clone(), run))
    });
    runs.collect()
}

/// Appends `signed` to `locket:declaration@1`, conditional on its newest event being at
/// `after`, or there being none; trying again while the log does not answer, until [`QUIET`]
/// has passed. Returns the event's offset.
///
/// # Errors
///
/// Returns [`Refusal::Superseded`] where another declaration was published after `after`, and the
/// log's error. A conflict with `signed` itself, an append acknowledged whose answer was lost, is
/// its publication.
async fn publish(log: &log::Log, signed: &Signed, after: Option<Offset>) -> Result<Offset> {
    let put = Put::publish(signed).when(after.map_or(When::Absent, When::At));
    match send::reached(QUIET, || log.append(vec![put.clone()])).await {
        Ok(offsets) => Ok(offsets.start),
        Err(log::Error::Conflict { .. }) => {
            let topic = <Signed as schema::Event>::TOPIC;
            let newest = send::reached(QUIET, || log.get(&topic, "")).await;
            let newest = newest.context("failed to read the declaration published")?;
            match newest {
                Some(event) if event.value == put.value => Ok(event.offset),
                _ => Err(Refusal::Superseded.into()),
            }
        }
        Err(error) => Err(anyhow!(error).context("failed to publish the declaration")),
    }
}

/// Asks `question` at the terminal, and returns whether the answer is `y` or `yes`.
///
/// # Errors
///
/// Returns [`Refusal::Unasked`] where standard input is no terminal, and the error of reading
/// it.
async fn ask(question: &'static str) -> Result<bool> {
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
    use schema::declaration::{Grants, Host, Platform, Source, World};
    use schema::deploy::{App, Secrets};
    use schema::interface::DNS;
    use schema::provider::machine::Ports;

    use super::*;

    const LOCKET: &str = "[locket]\nname = \"home\"\n\
                          [hosts.exeter]\nplatform = \"x86_64-linux\"\nroles = [\"store\", \"builder\"]\n\
                          modules = [\"base\"]\nusers = []\n";

    fn opened() -> Opened {
        let files =
            manifest::Files::parse([(manifest::Files::LOCKET, LOCKET)], []).expect("the files");
        let locket = files.locket(None).expect("the locket").clone();
        Opened {
            directory: Directory {
                path: PathBuf::from("/locket"),
                files,
            },
            locket,
        }
    }

    fn host(id: u8) -> Host {
        Host {
            id: iroh_base::SecretKey::from_bytes(&[id; 32])
                .public()
                .to_string()
                .parse()
                .expect("an endpoint id is a host's id"),
            platform: Platform::X86_64Linux,
            system: None,
            machine: None,
            network: BTreeMap::new(),
        }
    }

    fn declaration(hosts: &[(&str, u8)]) -> Declaration {
        Declaration {
            locket: Name::from_static("home"),
            serial: 1,
            hosts: hosts
                .iter()
                .map(|&(name, id)| (name.parse().expect("a name"), host(id)))
                .collect(),
            stores: vec![Name::from_static("exeter")],
            edges: Vec::new(),
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
        }
    }

    fn derivation(name: &str) -> deploy::Derivation {
        deploy::Derivation {
            path: format!("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-{name}.drv"),
            platform: machine::Platform::X8664Linux,
        }
    }

    fn evaluated() -> Evaluated {
        let exeter = deploy::Host {
            system: derivation("system"),
            network: Vec::new(),
            firewall: Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
            secrets: Secrets {
                services: Vec::new(),
                users: Vec::new(),
            },
        };
        let site = App {
            locked: "github:example/site/0c7ydlc".into(),
            derivation: derivation("site"),
            imports: Vec::new(),
            exports: Vec::new(),
            requirements: None,
        };
        Evaluated {
            hosts: vec![("exeter".into(), exeter)],
            apps: vec![("site".into(), site)],
        }
    }

    fn built_run(path: &str) -> Run {
        Run {
            derivation: StorePath(path.into()),
            state: State::Built {
                outputs: vec![StorePath(path.trim_end_matches(".drv").into())],
                component: None,
            },
        }
    }

    // The declaration is handed to each of its hosts but those that answered that they keep its
    // serial: one that keeps none or an older one, and one that did not answer, as a machine made
    // since the hosts were asked.
    #[test]
    fn a_declaration_is_handed_to_each_host_that_has_not_answered_that_it_keeps_it() {
        let mut next = declaration(&[("exeter", 1), ("laptop", 2), ("wells", 3), ("york", 4)]);
        next.serial = 3;
        let kept = BTreeMap::from([
            (Name::from_static("exeter"), Some(3)),
            (Name::from_static("laptop"), Some(2)),
            (Name::from_static("wells"), None),
        ]);
        assert_eq!(behind(&next, &kept), ["laptop", "wells", "york"]);
        assert_eq!(
            behind(&next, &BTreeMap::new()),
            ["exeter", "laptop", "wells", "york"]
        );
    }

    // The newest declaration the hosts keep is the one of the highest serial the locket's key
    // signed; one another key signed is passed over.
    #[test]
    fn the_newest_declaration_kept_is_the_highest_serial_the_locket_signed() {
        let root = Seed::<Root>::generate();
        let locket = root.child(&Name::from_static("home"));
        let other = Seed::<Root>::generate().child(&Name::from_static("home"));
        let at = |serial: u64, seed: &Seed<Locket>| {
            let declaration = Declaration {
                serial,
                ..declaration(&[("exeter", 1)])
            };
            Signed::sign(&declaration, seed)
        };
        let answers = [
            at(2, &locket),
            at(9, &other),
            at(3, &locket),
            at(1, &locket),
        ];
        let (_, declaration) = kept(answers, &locket.id()).expect("a declaration");
        assert_eq!(declaration.serial, 3);
        assert!(kept([at(4, &other)], &locket.id()).is_none());
    }

    // A deploy declares a second time only once every system and app is built.
    #[test]
    fn a_declaration_with_a_system_or_an_app_not_built_is_refused() {
        let opened = opened();
        let evaluated = evaluated();
        let refused = check(&opened, &evaluated, &Exists::default());
        assert!(
            matches!(&refused, Err(Refusal::Unbuilt(unbuilt)) if unbuilt == &["system of exeter", "app site"]),
            "{refused:?}"
        );
        let system = derivation("system").path;
        let site = derivation("site").path;
        let runs = BTreeMap::from([
            (system.clone(), built_run(&system)),
            (site.clone(), built_run(&site)),
        ]);
        let exists = Exists {
            systems: built_systems(&opened, &evaluated, &runs),
            ..with_apps(Exists::default(), &evaluated, &runs)
        };
        assert_eq!(
            exists.systems[&Name::from_static("exeter")],
            StorePath(system.trim_end_matches(".drv").into())
        );
        assert_eq!(
            exists.apps[&Name::from_static("site")],
            StorePath(site.trim_end_matches(".drv").into())
        );
        assert!(check(&opened, &evaluated, &exists).is_ok());
    }

    // Each derivation is named by what it is the derivation of: a host's system, or an app.
    #[test]
    fn each_derivation_is_named_by_what_it_builds() {
        let named: Vec<String> = derivations(&opened(), &evaluated())
            .into_iter()
            .map(|(of, _)| of)
            .collect();
        assert_eq!(named, ["system of exeter", "app site"]);
    }

    // Two declarations are the same where they state the same, whatever their serials.
    #[test]
    fn serials_do_not_make_declarations_differ() {
        let first = declaration(&[("exeter", 2)]);
        let next = Declaration {
            serial: 7,
            ..first.clone()
        };
        assert!(same(&first, &next));
        assert!(!same(&first, &declaration(&[("exeter", 3)])));
    }

    // The one component of the command that exports an interface is found by its world; none,
    // or several, is refused.
    #[test]
    fn the_component_that_exports_an_interface_is_found_by_its_world() {
        let exporting = |exports: &[&str]| Component {
            source: Source::Native,
            world: World {
                imports: Vec::new(),
                exports: exports.iter().map(|&export| export.to_owned()).collect(),
            },
            hosts: Vec::new(),
            names: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 0,
        };
        let mut command = BTreeMap::from([
            (Name::from_static("deploy"), exporting(&[DEPLOY])),
            (Name::from_static("cloudflare"), exporting(&[DNS])),
        ]);
        assert_eq!(
            exporter(&command, DEPLOY).expect("deploy").as_str(),
            "deploy"
        );
        assert!(matches!(
            exporter(&command, MACHINE),
            Err(Refusal::Unexported(MACHINE))
        ));
        command.insert(Name::from_static("other"), exporting(&[DEPLOY]));
        assert!(matches!(
            exporter(&command, DEPLOY),
            Err(Refusal::Unexported(DEPLOY))
        ));
    }

    // A path the command grants is absolute under its kernel's root.
    #[test]
    fn a_granted_path_is_under_the_kernel_s_root() {
        let given = given(
            Path::new("/tmp/root"),
            Path::new("/tmp/root/locket"),
            Path::new("/tmp/root/images"),
            5000,
        )
        .expect("under");
        assert_eq!(
            given,
            BTreeMap::from([
                (setting::DIRECTORY.to_owned(), "/locket".to_owned()),
                (setting::IMAGES.to_owned(), "/images".to_owned()),
                (PORT.to_owned(), "5000".to_owned()),
            ])
        );
        assert_eq!(
            granted(Path::new("/"), Path::new("/home/dyl/locket")).expect("under"),
            "/home/dyl/locket"
        );
        assert!(matches!(
            granted(Path::new("/tmp/root"), Path::new("/locket")),
            Err(Refusal::Outside(_))
        ));
    }

    // A host's credential is the one the key derives on the locket's relay.
    #[test]
    fn the_key_derives_each_host_s_credential() {
        let root = Seed::<Root>::generate();
        let opened = opened();
        let exists = keys(&root, &opened.locket);
        let exeter = Name::from_static("exeter");
        let names = Names {
            locket: Name::from_static("home"),
            host: exeter.clone(),
        };
        let credential = Credential::new(&root, names, None);
        assert_eq!(exists.credentials[&exeter], credential.to_bytes().to_vec());
    }

    // The files reach their locket by asking each host they state; a host reaches its locket by
    // its membership, asking itself.
    #[test]
    fn the_files_ask_each_host_and_a_host_s_membership_asks_itself() {
        let home: Name = "home".parse().expect("a name");
        let exeter: Name = "exeter".parse().expect("a name");
        assert_eq!(
            Reach::from(&opened().locket),
            Reach {
                locket: home.clone(),
                relay: None,
                hosts: vec![exeter.clone()],
            }
        );
        let relay: RelayUrl = "https://relay.example.org/".parse().expect("a relay");
        let laptop: Name = "laptop".parse().expect("a name");
        let membership = Membership {
            locket: home.clone(),
            host: laptop.clone(),
            relay: Some(relay.clone()),
        };
        assert_eq!(
            Reach::from(membership),
            Reach {
                locket: home,
                relay: Some(relay),
                hosts: vec![laptop],
            }
        );
    }
}
