//! The operator on a [`Machine`]: where it finds a locket ([`Within`]), how it reaches one
//! ([`Address`]), and its kernel ([`Operator`]), which observes the hosts and the log and learns
//! from them the declaration [`Running`] ([`running`]). A declaration is handed to a host by
//! [`hand`] alone.
//!
//! A request the operator's kernel sends is sent again with backoff while it is answered `retry`
//! ([`ask`]), and an operation of the log while its error is transient ([`retried`]); a read of
//! the log by its subscriptions is given [`REACH`] to answer ([`reached`]).
//!
//! The operator's kernel keeps its blob store in memory for every subcommand, so any number of
//! commands run at once; a deploy alone takes the lock of the locket's state ([`Operator::lock`]),
//! one deploy at a time.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use backon::{ExponentialBuilder, Retryable as _};
use identity::{Id, Locket, RelayUrl, Root, Seed};
use kernel::{Directories, Kernel, Message, Room};
use log::{Offset, When};
use manifest::HostFile;
use schema::declaration::{Component, Declaration, Signed};
use schema::kernel::{Declare, Declared as Kept};
use schema::native::{self, Request};
use schema::{Name, Transient as _};

use crate::Machine;
use crate::deploy::Refusal;
use crate::files::Directory;

/// How long each host is given to answer which declaration it keeps.
const ASKED: Duration = Duration::from_secs(10);

/// How long a host is given to take a declaration handed to it, where its machine is not being
/// made.
pub(crate) const HANDED: Duration = Duration::from_secs(10);

/// How long a request answered `retry` is sent again for.
pub(crate) const ASK: Duration = Duration::from_secs(120);

/// How long the log is given to answer.
const REACH: Duration = Duration::from_secs(30);

/// The backoff between the attempts of a request answered `retry`, and of an operation of the
/// log that failed for now.
pub(crate) const BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(50))
    .with_max_delay(Duration::from_secs(2))
    .without_max_times();

/// The file of a locket's state whose lock a deploy holds.
const LOCK: &str = "lock";

/// Where a command finds the locket: the directory `-C` names, or else the working directory,
/// each resolved by the command that reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Within {
    /// The directory `-C` names, as typed. `deploy`, `diff` and `cost` read the locket's
    /// files in it or else the working directory, or the nearest directory above that holds them;
    /// `status`, `logs` and `ssh` read them where it is named, and else this machine's host
    /// file, as the host's system installs it.
    named: Option<PathBuf>,
    /// The working directory, which a relative `named` is under.
    working: PathBuf,
}

/// The locket's files, opened, and the locket the command acts on.
#[derive(Debug, Clone)]
pub(crate) struct Opened {
    /// The locket's directory and its files.
    pub(crate) directory: Directory,
    /// The locket.
    pub(crate) locket: manifest::Locket,
}

impl Opened {
    /// Returns the locket's seed, which `root` derives by its name.
    #[must_use]
    pub(crate) fn seed(&self, root: &Seed<Root>) -> Seed<Locket> {
        root.child(&self.locket.name)
    }

    /// Returns the files of `directory`, whose lockets' files nix read as `lockets`, and the
    /// locket `locket` of them, or the one they state.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Directory::read`], and [`Refusal::Manifest`] where the files
    /// state no such locket.
    pub(crate) fn read(
        directory: &Path,
        lockets: &BTreeMap<String, manifest::Read>,
        locket: Option<&Name>,
    ) -> Result<Opened> {
        let directory = Directory::read(directory, lockets)?;
        let opened = directory.files.locket(locket).map_err(Refusal::Manifest)?;
        Ok(Opened {
            locket: opened.clone(),
            directory,
        })
    }
}

impl Within {
    /// Returns where a command finds the locket: the directory `named`, as `-C` names it, or else
    /// `working`.
    pub(crate) fn new(named: Option<PathBuf>, working: &Path) -> Within {
        Within {
            named,
            working: working.to_owned(),
        }
    }

    /// Returns the directory the command runs in, absolute.
    ///
    /// # Errors
    ///
    /// Returns an error where the directory does not resolve.
    pub(crate) fn directory(&self) -> Result<PathBuf> {
        let typed = self.named.as_deref().unwrap_or(Path::new("."));
        std::fs::canonicalize(self.working.join(typed))
            .with_context(|| format!("failed to resolve `{}`", typed.display()))
    }

    /// Returns the directory of the locket's files: the nearest of the directory and those above
    /// it that holds them, or the directory itself.
    ///
    /// # Errors
    ///
    /// As [`Within::directory`].
    pub(crate) fn files(&self) -> Result<PathBuf> {
        let path = self.directory()?;
        Ok(Directory::nearest(&path).unwrap_or(&path).to_owned())
    }

    /// Returns the files of the locket `locket`, or the one they state, as nix reads the lockets'
    /// files on `machine` and evaluates no host.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Nix`] where nix refuses the files, and the errors of [`Opened::read`].
    pub(crate) async fn opened(&self, machine: &Machine, locket: Option<&Name>) -> Result<Opened> {
        let directory = self.files()?;
        let lockets = machine
            .nix()
            .lockets(&directory)
            .await
            .map_err(Refusal::Nix)?;
        Opened::read(&directory, &lockets, locket)
    }

    /// Returns what `status`, `logs` and `ssh` reach the locket `locket` by: where `-C` names
    /// the locket's files, the files; else `machine`'s host file.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Within::opened`] where `-C` names the files; else
    /// [`Refusal::Unfound`] where the machine is no host of a locket, [`Refusal::Foreign`] where
    /// `locket` is another, and the errors of reading the host file.
    pub(crate) async fn address(
        &self,
        machine: &Machine,
        locket: Option<&Name>,
    ) -> Result<Address> {
        if self.named.is_some() {
            return Ok(Address::from(&self.opened(machine, locket).await?.locket));
        }
        let file = machine.host_file()?.ok_or(Refusal::Unfound)?;
        match locket {
            Some(named) if *named != file.locket => Err(Refusal::Foreign {
                named: named.clone(),
                member: file.locket,
            }
            .into()),
            _ => Ok(file.into()),
        }
    }
}

/// What the operator's kernel reaches a locket by: the locket's name, by which the key derives the
/// locket's seed; its relay, which the kernel's endpoint homes on beside iroh's; and the hosts it
/// asks for the declaration each keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Address {
    /// The locket's name.
    pub(crate) locket: Name,
    /// The locket's relay; `None` for iroh's alone.
    pub(crate) relay: Option<RelayUrl>,
    /// The hosts asked for the declaration each keeps.
    pub(crate) hosts: Vec<Name>,
}

impl From<&manifest::Locket> for Address {
    /// Returns how the locket's files reach it: asking each host they state.
    fn from(locket: &manifest::Locket) -> Address {
        Address {
            locket: locket.name.clone(),
            relay: locket.relay.clone(),
            hosts: locket.hosts.keys().cloned().collect(),
        }
    }
}

impl From<HostFile> for Address {
    /// Returns how a host of the locket reaches it by its host file: asking itself.
    fn from(file: HostFile) -> Address {
        Address {
            locket: file.locket,
            relay: file.relay,
            hosts: vec![file.host],
        }
    }
}

/// The declaration the hosts run: the newest the locket signed that a host, the operator's
/// kernel or the log holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Running {
    /// The declaration, signed.
    pub(crate) signed: Signed,
    /// What it declares.
    pub(crate) declaration: Declaration,
    /// What the log held of `locket:declaration` as it was observed, on which a publish is
    /// conditional ([`after`]); `None` where the log did not answer.
    pub(crate) logged: Option<Logged>,
    /// Whether the log's newest holds this declaration; `false` where a deploy handed it to the
    /// hosts and did not publish it, or the log did not answer.
    pub(crate) published: bool,
}

/// The operator of one locket on a machine: the key, how the locket is reached, and the machine.
#[derive(Debug)]
pub(crate) struct Operator<'a> {
    root: &'a Seed<Root>,
    address: Address,
    machine: &'a Machine,
}

impl<'a> Operator<'a> {
    /// Returns the operator of the locket `address` reaches, whose key is `root`, on `machine`.
    #[must_use]
    pub(crate) fn new(
        root: &'a Seed<Root>,
        address: Address,
        machine: &'a Machine,
    ) -> Operator<'a> {
        Operator {
            root,
            address,
            machine,
        }
    }

    /// Returns the locket's seed, which the key derives by its name.
    #[must_use]
    pub(crate) fn seed(&self) -> Seed<Locket> {
        self.root.child(&self.address.locket)
    }

    /// Returns the machine.
    #[must_use]
    pub(crate) fn machine(&self) -> &'a Machine {
        self.machine
    }

    /// Returns the directories of the operator's kernel of the locket: the machine's root, and
    /// its state that of the locket's name.
    ///
    /// # Errors
    ///
    /// Returns [`Unset::State`](crate::machine::Unset::State) where the machine states no
    /// directory of state.
    fn directories(&self) -> Result<Directories> {
        let state = self.machine.state.clone()?;
        Ok(Directories {
            root: self.machine.root.clone(),
            state: state.join(self.address.locket.as_str()),
        })
    }

    /// Starts the operator's kernel, running `components` of the release, each directory their
    /// `filesystem` grants name made under its root. Its blob store is in memory, and it takes no
    /// lock.
    ///
    /// # Errors
    ///
    /// Returns the errors of the machine's release and directories, of making a granted
    /// directory, of the endpoint and of the kernel.
    pub(crate) async fn kernel(&self, components: BTreeMap<Name, Component>) -> Result<Kernel> {
        let release = self.machine.release.clone()?;
        let directories = self.directories()?;
        let granted = components.values();
        for path in granted.flat_map(|component| component.grants.filesystem.keys()) {
            let directory = self.machine.root.join(path.trim_start_matches('/'));
            std::fs::create_dir_all(&directory)
                .with_context(|| format!("failed to make `{}`", directory.display()))?;
        }
        let name = self.address.locket.clone();
        let relay = self.address.relay.clone();
        let made = (self.machine.kernels)(name, self.seed(), relay, components, directories);
        let builder = made.await.context("failed to bind the endpoint")?;
        let builder = builder
            .release(&release.components)
            .room(Room::Memory(Default::default()));
        builder.start().await.context("failed to start the kernel")
    }

    /// Takes the lock of the locket's state, which a deploy holds while it runs; returns the
    /// file, which holds the lock until it is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Locked`] where another deploy holds it, and an error where the file
    /// does not open.
    pub(crate) fn lock(&self) -> Result<std::fs::File> {
        let state = self.directories()?.state;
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
            Err(std::fs::TryLockError::WouldBlock) => {
                Err(Refusal::Locked(self.address.locket.clone()).into())
            }
            Err(std::fs::TryLockError::Error(error)) => {
                Err(anyhow!(error).context(format!("failed to lock `{}`", path.display())))
            }
        }
    }

    /// Returns the declaration the hosts run, and the serial of the one each host that answers
    /// keeps, as [`running`] decides them from what is observed; it hands no host a declaration.
    ///
    /// Each host of the address is asked, at once, for the one it keeps. Where the operator's
    /// kernel or a host keeps one, the log's newest is read, `kernel` having taken the newest
    /// they keep so as to reach the log's hosts; a log that does not answer, as where too few of
    /// its hosts hold a declaration to begin it, is observed so. Then `kernel` takes the running
    /// declaration, by which it routes what the command sends after. `None` where none is kept:
    /// the locket's first deploy.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Unreachable`] where no host answers and the log does not answer, or
    /// the log refuses the read, and the kernel's refusal of a declaration.
    pub(crate) async fn running(
        &self,
        kernel: &Kernel,
    ) -> Result<(Option<Running>, BTreeMap<Name, Option<u64>>)> {
        let id = self.seed().id();
        let held = kernel.declaration();
        let held = held.map(|held| Signed::sign(&held, &self.seed()));
        let answers = self.kept(kernel).await;
        let (kept, serials) = running(&id, held.clone(), &answers, None);
        let Some(kept) = kept else {
            return Ok((None, serials));
        };
        route(kernel, &kept)?;
        let logged = match logged(kernel).await {
            Ok(logged) => Some(logged),
            Err(error) if answers.is_empty() || !error.is_transient() => {
                return Err(Refusal::Unreachable(error).into());
            }
            Err(_) => None,
        };
        let (running, serials) = running(&id, held, &answers, logged);
        if let Some(running) = &running {
            route(kernel, running)?;
        }
        Ok((running, serials))
    }

    /// Returns the declaration each host of the address that answers within [`ASKED`] keeps, or
    /// none.
    async fn kept(&self, kernel: &Kernel) -> BTreeMap<Name, Option<Signed>> {
        let component = Name::from_static(native::KERNEL);
        let asked = self.address.hosts.iter().map(|host| {
            let component = &component;
            async move {
                let asked = kernel.request(component, Some(host), component, Kept);
                let answered = tokio::time::timeout(ASKED, asked).await;
                Some((host.clone(), answered.ok()?.ok()?.value))
            }
        });
        let answers = futures::future::join_all(asked).await;
        answers.into_iter().flatten().collect()
    }
}

/// What the log holds of `locket:declaration`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Logged {
    /// The offset of its newest event; `None` where it holds none.
    pub(crate) after: Option<Offset>,
    /// The declaration that event holds.
    pub(crate) signed: Option<Signed>,
}

/// Returns what the log holds of `locket:declaration` now, read through `kernel` within
/// [`REACH`].
///
/// # Errors
///
/// Returns the log's error, transient where it does not answer.
pub(crate) async fn logged(kernel: &Kernel) -> std::result::Result<Logged, log::Error> {
    let declarations = kernel.log().topic::<Signed>();
    let newest = reached(declarations.newest()).await?;
    Ok(Logged {
        after: newest.as_ref().map(|event| event.offset),
        signed: newest.and_then(|event| event.value),
    })
}

/// Returns the declaration the hosts run, and the serial of the one each host of `answers`
/// keeps, or none: of the declarations the locket whose id is `id` signed, the one `held`, the
/// operator's kernel's, then each host's of `answers`, then `logged`'s, each taken where it
/// supersedes the one taken before. `logged` is `None` where the log did not answer, and the
/// running declaration is then the newest of the others, unpublished. `None` where there is none.
pub(crate) fn running(
    id: &Id<Locket>,
    held: Option<Signed>,
    answers: &BTreeMap<Name, Option<Signed>>,
    logged: Option<Logged>,
) -> (Option<Running>, BTreeMap<Name, Option<u64>>) {
    let opened = |signed: Signed| Some((signed.open(id).ok()?, signed));
    let serials = answers.iter().map(|(host, signed)| {
        let opened = signed.clone().and_then(opened);
        (
            host.clone(),
            opened.map(|(declaration, _)| declaration.serial),
        )
    });
    let logged_signed = logged.as_ref().and_then(|logged| logged.signed.clone());
    let logged_declaration = logged_signed.and_then(opened);
    let kept = held.into_iter().chain(answers.values().flatten().cloned());
    let newest = kept.filter_map(opened).chain(logged_declaration.clone());
    let newest = newest.fold(None, |newest: Option<(Declaration, Signed)>, next| {
        let serial = newest.as_ref().map(|(declaration, _)| declaration.serial);
        if next.0.supersedes(serial) {
            Some(next)
        } else {
            newest
        }
    });
    let running = newest.map(|(declaration, signed)| Running {
        published: logged_declaration.is_some_and(|(logged, _)| logged == declaration),
        signed,
        declaration,
        logged,
    });
    (running, serials.collect())
}

/// Returns what publishing `running` is conditional on, `logged` being what the log holds of
/// `locket:declaration`, read before: its newest event, or none, where `running` supersedes the
/// declaration it holds; `None` where it holds `running`, which is published.
///
/// # Errors
///
/// Returns [`Refusal::Superseded`] where the log holds another declaration `running` does not
/// supersede.
pub(crate) fn after(
    id: &Id<Locket>,
    running: &Running,
    logged: &Logged,
) -> std::result::Result<Option<When>, Refusal> {
    let held = logged.signed.as_ref().map(|signed| signed.open(id));
    let held = held.and_then(std::result::Result::ok);
    if held.as_ref() == Some(&running.declaration) {
        return Ok(None);
    }
    if !running.declaration.supersedes(held.map(|held| held.serial)) {
        return Err(Refusal::Superseded);
    }
    Ok(Some(logged.after.map_or(When::Absent, When::At)))
}

/// Has `kernel` take the declaration `running`, by which it routes the requests the command
/// sends.
///
/// # Errors
///
/// Returns the kernel's refusal of it.
fn route(kernel: &Kernel, running: &Running) -> Result<()> {
    (kernel.declare(running.signed.clone()))
        .map_err(|error| anyhow!(error).context("the kernel refused the declaration"))
}

/// Hands each of `hosts` the signed declaration `signed`, at once, each sent again with backoff
/// while it answers `retry` for the time `within` gives it. Returns each host that took it, with
/// the IP addresses its kernel's endpoint holds, as it answered.
pub(crate) async fn hand(
    kernel: &Kernel,
    hosts: &[Name],
    signed: &Signed,
    within: impl Fn(&Name) -> Duration,
) -> BTreeMap<Name, Vec<String>> {
    let component = Name::from_static(native::KERNEL);
    let request = Declare {
        signed: signed.clone(),
    };
    let handed = hosts.iter().map(|host| {
        let within = within(host);
        let handed = ask(kernel, Some(host), &component, &request, within);
        async move {
            let addresses = tokio::time::timeout(within, handed).await.ok()?.ok()?;
            Some((host.clone(), addresses))
        }
    });
    let handed = futures::future::join_all(handed).await;
    handed.into_iter().flatten().collect()
}

/// Returns the response of the component `component` of the kernel of `host`, or of `kernel`
/// itself where `host` is `None`, to `request`, sent again with [`BACKOFF`] while it is answered
/// `retry` until `within` has passed.
///
/// # Errors
///
/// Returns the request's error.
pub(crate) async fn ask<R: Request + Clone>(
    kernel: &Kernel,
    host: Option<&Name>,
    component: &Name,
    request: &R,
    within: Duration,
) -> schema::Result<R::Response> {
    let message = || Message::from(request.clone());
    send(kernel, host, component, message, within).await
}

/// Returns the response of the component `component` of the kernel of `host`, or of `kernel`
/// itself where `host` is `None`, to the request `message` makes for each attempt, sent again
/// with [`BACKOFF`] while it is answered `retry` until `within` has passed.
///
/// # Errors
///
/// Returns the request's error.
pub(crate) async fn send<R: Request>(
    kernel: &Kernel,
    host: Option<&Name>,
    component: &Name,
    message: impl Fn() -> Message<R>,
    within: Duration,
) -> schema::Result<R::Response> {
    let sender = Name::from_static(native::KERNEL);
    let deadline = tokio::time::Instant::now() + within;
    let attempt = || async {
        let response = kernel
            .request::<R>(&sender, host, component, message())
            .await?;
        Ok(response.value)
    };
    attempt
        .retry(BACKOFF)
        .when(|error: &schema::Error| {
            error.is_transient() && tokio::time::Instant::now() < deadline
        })
        .notify(|error, _| tracing::debug!("sending again: {error}"))
        .await
}

/// Returns what `read`, a read of the log by its subscriptions, returns within [`REACH`].
///
/// # Errors
///
/// Returns the error of `read`, or [`log::Error::Unavailable`] whose source is
/// [`Elapsed`](tokio::time::error::Elapsed) once [`REACH`] has passed.
pub(crate) async fn reached<T>(
    read: impl Future<Output = std::result::Result<T, log::Error>>,
) -> std::result::Result<T, log::Error> {
    match tokio::time::timeout(REACH, read).await {
        Ok(read) => read,
        Err(elapsed) => Err(log::Error::Unavailable(Box::new(elapsed))),
    }
}

/// Returns what `operation` returns once it is not a transient error of the log, calling it
/// again with [`BACKOFF`] for [`REACH`]: an append.
///
/// # Errors
///
/// Returns the log's error that is not transient, or the last one once [`REACH`] has passed.
pub(crate) async fn retried<T, F>(
    operation: impl FnMut() -> F,
) -> std::result::Result<T, log::Error>
where
    F: Future<Output = std::result::Result<T, log::Error>>,
{
    let deadline = tokio::time::Instant::now() + REACH;
    operation
        .retry(BACKOFF)
        .when(|error: &log::Error| error.is_transient() && tokio::time::Instant::now() < deadline)
        .await
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeMap;

    use identity::{Locket, Seed};
    use log::When;
    use schema::declaration::{Declaration, Signed};
    use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, declaration, root};

    use super::{Logged, Running, after, running};
    use crate::deploy::Refusal;

    /// Returns the seed of the canonical locket.
    fn locket() -> Seed<Locket> {
        root(0).child(&LOCKET)
    }

    /// Returns the canonical declaration at `serial`, signed by `locket`.
    fn signed(serial: u64, locket: &Seed<Locket>) -> (Declaration, Signed) {
        let declaration = Declaration {
            serial,
            ..declaration()
        };
        let signed = Signed::sign(&declaration, locket);
        (declaration, signed)
    }

    /// Returns a log whose newest event, at offset 7, holds `signed`.
    fn logged(signed: &Signed) -> Logged {
        Logged {
            after: Some(7.into()),
            signed: Some(signed.clone()),
        }
    }

    #[test]
    fn the_running_declaration_is_the_newest_the_kernel_a_host_or_the_log_keeps() {
        let locket = locket();
        let [one, two, three] = [1, 2, 3].map(|serial| signed(serial, &locket));
        let answers = BTreeMap::from([
            (CLOUD, Some(one.1.clone())),
            (GUEST, Some(two.1.clone())),
            (LAPTOP, None),
        ]);
        let held = Some(one.1.clone());
        let id = locket.id();
        let (from_hosts, serials) = running(&id, held.clone(), &answers, Some(logged(&one.1)));
        assert_eq!(from_hosts.map(|running| running.declaration), Some(two.0));
        let serials: Vec<Option<u64>> = serials.into_values().collect();
        assert_eq!(serials, [Some(1), Some(2), None]);
        let (from_log, _) = running(&id, held, &answers, Some(logged(&three.1)));
        let published = Running {
            signed: three.1.clone(),
            declaration: three.0,
            logged: Some(logged(&three.1)),
            published: true,
        };
        assert_eq!(from_log, Some(published));
        let (from_kernel, _) = running(&id, Some(three.1), &answers, Some(logged(&one.1)));
        assert_eq!(from_kernel.map(|running| running.published), Some(false));
    }

    #[test]
    fn a_log_that_does_not_answer_leaves_the_newest_a_host_keeps_running_unpublished() {
        let locket = locket();
        let (declaration, one) = signed(1, &locket);
        let answers = BTreeMap::from([(CLOUD, Some(one.clone())), (GUEST, None), (LAPTOP, None)]);
        let (running, serials) = running(&locket.id(), None, &answers, None);
        let unpublished = Running {
            signed: one,
            declaration,
            logged: None,
            published: false,
        };
        assert_eq!(running, Some(unpublished));
        let serials: Vec<Option<u64>> = serials.into_values().collect();
        assert_eq!(serials, [Some(1), None, None]);
    }

    #[test]
    fn a_declaration_another_locket_signed_is_passed_over() {
        let locket = locket();
        let other = root(1).child(&LOCKET);
        let (declaration, ours) = signed(1, &locket);
        let answers = BTreeMap::from([(CLOUD, Some(ours)), (GUEST, Some(signed(2, &other).1))]);
        let (running, serials) = running(&locket.id(), None, &answers, None);
        assert_eq!(
            running.map(|running| running.declaration),
            Some(declaration)
        );
        assert_eq!(serials[&GUEST], None);
    }

    #[test]
    fn nothing_runs_where_nothing_is_kept() {
        let answers = BTreeMap::from([(CLOUD, None)]);
        let empty = Some(Logged::default());
        let (running, serials) = running(&locket().id(), None, &answers, empty);
        assert_eq!(running, None);
        assert_eq!(serials, BTreeMap::from([(CLOUD, None)]));
    }

    #[test]
    fn a_publish_is_conditional_on_the_log_it_supersedes_and_refused_where_it_does_not() {
        let locket = locket();
        let id = locket.id();
        let [one, two] = [1, 2].map(|serial| signed(serial, &locket));
        let running = Running {
            signed: two.1.clone(),
            declaration: two.0,
            logged: None,
            published: false,
        };
        let absent = after(&id, &running, &Logged::default());
        assert_eq!(absent.ok(), Some(Some(When::Absent)));
        let at = after(&id, &running, &logged(&one.1));
        assert_eq!(at.ok(), Some(Some(When::At(7.into()))));
        assert_eq!(after(&id, &running, &logged(&two.1)).ok(), Some(None));
        let other = Declaration {
            hosts: BTreeMap::new(),
            ..running.declaration.clone()
        };
        let other = logged(&Signed::sign(&other, &locket));
        assert_matches!(after(&id, &running, &other), Err(Refusal::Superseded));
    }
}
