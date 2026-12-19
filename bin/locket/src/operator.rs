//! The operator on a [`Machine`]. [`Within`] finds a locket, [`Address`] reaches it, and
//! [`Operator`] runs the operator's kernel, which reads the hosts and the database to find the
//! [`Running`] declaration ([`running`]). Only [`hand`] sends a declaration to a host.
//!
//! A request from the operator's kernel ([`send`]) and a database operation are retried with
//! backoff while their error is transient ([`retried`]). A read of the database through its
//! subscriptions has [`REACH`] to complete ([`reached`]).
//!
//! The operator's kernel runs the database as its native component `database` ([`Local`]), a
//! client of the members that keeps its bodies in memory and none of the database, so any number
//! of commands can run at once. Only a deploy takes the lock on the locket's state
//! ([`Operator::lock`]), so one deploy runs at a time.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use backon::{ExponentialBuilder, Retryable as _};
use bytes::Bytes;
use database::Database;
use futures::TryStreamExt as _;
use identity::{Id, Locket, RelayUrl, Root, Seed};
use kernel::{Directories, Kernel, Message};
use manifest::HostFile;
use object_store::memory::InMemory;
use schema::database::{Database as _, Expected, Offset, Topic};
use schema::declaration::{Component, Declaration, Envelope, Unopened};
use schema::kernel::{Declare, Declared};
use schema::{Name, Principal, Transient as _};
use schema::{Request, native};

use crate::Machine;
use crate::Refusal;
use crate::files::Directory;

/// How long each host has to report which declaration it stores.
const ASKED: Duration = Duration::from_secs(10);

/// How long a host has to accept a declaration sent to it, if its machine is not being created.
pub(crate) const HANDED: Duration = Duration::from_secs(10);

/// How long a request is retried while the response is `retry`.
pub(crate) const ASK: Duration = Duration::from_secs(120);

/// How long the database has to respond.
pub(crate) const REACH: Duration = Duration::from_secs(30);

/// The backoff between attempts of a request whose response is `retry`, and of a database
/// operation that failed with a transient error.
pub(crate) const BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(50))
    .with_max_delay(Duration::from_secs(2))
    .without_max_times();

/// The file in a locket's state that a deploy locks.
const LOCK: &str = "lock";

/// Where a command finds the locket: the directory passed with `-C`, otherwise the working
/// directory. The command that reads it resolves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Within {
    /// The directory passed with `-C`, as typed. `deploy` and `diff` read the locket's files
    /// from it (otherwise from the working directory), or from the nearest directory above
    /// that contains them. `status`, `logs` and `ssh` read the files from it if it is given,
    /// otherwise this machine's host file, as the host's system installs it.
    named: Option<PathBuf>,
    /// The working directory, which a relative `named` is resolved against.
    working: PathBuf,
}

impl Within {
    /// Returns where a command finds the locket: the directory `named`, as passed with `-C`,
    /// otherwise `working`.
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
    /// Returns an error if the directory cannot be resolved.
    pub(crate) fn directory(&self) -> Result<PathBuf> {
        let typed = self.named.as_deref().unwrap_or(Path::new("."));
        std::fs::canonicalize(self.working.join(typed))
            .with_context(|| format!("failed to resolve `{}`", typed.display()))
    }

    /// Returns the directory of the locket's files: the nearest of the directory and its
    /// ancestors that contains them, otherwise the directory itself.
    ///
    /// # Errors
    ///
    /// As [`Within::directory`].
    pub(crate) fn files(&self) -> Result<PathBuf> {
        let path = self.directory()?;
        Ok(Directory::nearest(&path).unwrap_or(&path).to_owned())
    }

    /// Returns the files of the locket `locket`, or of the only locket they declare, as read by
    /// nix on `machine` without evaluating any host.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Nix`] if nix rejects the files, and the errors of [`Directory::read`].
    pub(crate) async fn opened(
        &self,
        machine: &Machine,
        locket: Option<&Name>,
    ) -> Result<Directory> {
        let directory = self.files()?;
        let lockets = machine
            .nix()
            .lockets(&directory)
            .await
            .map_err(Refusal::Nix)?;
        Directory::read(&directory, lockets, locket)
    }

    /// Returns the address `status`, `logs` and `ssh` use to reach the locket `locket`: from the
    /// locket's files if `-C` is given, otherwise from `machine`'s host file.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Within::opened`] if `-C` is given. Otherwise returns
    /// [`Refusal::Unfound`] if the machine is not a host of any locket, [`Refusal::Foreign`] if
    /// `locket` names a different locket, and the errors of reading the host file.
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

/// The address the operator's kernel uses to reach a locket: the locket's name, from which the
/// key derives the locket's seed; its relay, which the kernel's endpoint uses as its home relay
/// alongside iroh's; and the hosts it asks for their stored declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Address {
    /// The locket's name.
    pub(crate) locket: Name,
    /// The locket's relay; `None` to use only iroh's.
    pub(crate) relay: Option<RelayUrl>,
    /// The hosts asked for their stored declarations.
    pub(crate) hosts: Vec<Name>,
}

impl From<&manifest::Locket> for Address {
    /// Returns the address from the locket's files, which asks each host they list.
    fn from(locket: &manifest::Locket) -> Address {
        Address {
            locket: locket.name.clone(),
            relay: locket.relay_url(),
            hosts: locket.hosts.keys().cloned().collect(),
        }
    }
}

impl From<HostFile> for Address {
    /// Returns the address from a host's host file, which asks only that host.
    fn from(file: HostFile) -> Address {
        Address {
            locket: file.locket,
            relay: file.relay,
            hosts: vec![file.host],
        }
    }
}

/// A declaration as signed: its envelope, and its body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Signed {
    /// The envelope, which the locket's key signs.
    pub(crate) envelope: Envelope,
    /// The body, the declaration's encoding.
    pub(crate) body: Vec<u8>,
}

impl Signed {
    /// Returns `declaration` signed by the locket seed `locket`.
    pub(crate) fn sign(declaration: &Declaration, locket: &Seed<Locket>) -> Signed {
        let (envelope, body) = Envelope::seal(declaration, locket);
        Signed { envelope, body }
    }

    /// Returns the declaration, if the locket whose id is `locket` signed it and this version
    /// reads its format.
    ///
    /// # Errors
    ///
    /// Returns the reason [`Envelope::open`] gives.
    pub(crate) fn open(&self, locket: &Id<Locket>) -> std::result::Result<Declaration, Unopened> {
        self.envelope.open(&self.body, locket)
    }
}

impl From<(Envelope, Vec<u8>)> for Signed {
    fn from((envelope, body): (Envelope, Vec<u8>)) -> Signed {
        Signed { envelope, body }
    }
}

/// The declaration the hosts run: the newest declaration signed by the locket that a host, the
/// operator's kernel or the database has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Running {
    /// The signed declaration.
    pub(crate) signed: Signed,
    /// The opened declaration.
    pub(crate) declaration: Declaration,
    /// The newest event of `locket.declaration.v8` in the database when it was read, on which a
    /// publish is conditional ([`after`]); `None` if the database did not respond.
    pub(crate) published: Option<Published>,
}

/// The operator of one locket on a machine: the root key, the locket's address, and the machine.
#[derive(Debug)]
pub(crate) struct Operator<'a> {
    root: &'a Seed<Root>,
    address: Address,
    machine: &'a Machine,
}

impl<'a> Operator<'a> {
    /// Returns the operator on `machine` of the locket at `address`, with the root key `root`.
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

    /// Returns the locket's seed, derived from the root key by the locket's name.
    #[must_use]
    pub(crate) fn seed(&self) -> Seed<Locket> {
        self.root.child(&self.address.locket)
    }

    /// Returns the machine.
    #[must_use]
    pub(crate) fn machine(&self) -> &'a Machine {
        self.machine
    }

    /// Returns the directories of the operator's kernel for the locket: the machine's root, and
    /// a state directory named after the locket inside the machine's state directory.
    ///
    /// # Errors
    ///
    /// Returns [`Unset::State`](crate::machine::Unset::State) if the machine has no state
    /// directory configured.
    fn directories(&self) -> Result<Directories> {
        let state = self.machine.state.clone()?;
        Ok(Directories {
            root: self.machine.root.clone(),
            state: state.join(self.address.locket.as_str()),
        })
    }

    /// Starts the operator's kernel running `components` of the release and the database. The
    /// database keeps bodies in memory, and the kernel takes no lock.
    ///
    /// # Errors
    ///
    /// Returns the errors of the machine's release and directories, of the endpoint and of the
    /// kernel.
    pub(crate) async fn kernel(&self, components: BTreeMap<Name, Component>) -> Result<Local> {
        let release = self.machine.release.clone()?;
        let directories = self.directories()?;
        let name = self.address.locket.clone();
        let relay = self.address.relay.clone();
        let directory = directories.state.join(native::DATABASE.as_str());
        let database = Database::new(None, directory, Arc::new(InMemory::new()));
        let bound = (self.machine.kernels)(name, self.seed(), relay, components, directories);
        let builder = bound.await.context("failed to bind the endpoint")?;
        let builder =
            (builder.release(&release.components)).native(native::DATABASE, database.clone());
        let kernel = builder
            .start()
            .await
            .context("failed to start the kernel")?;
        Ok(Local { kernel, database })
    }

    /// Locks the locket's state for the duration of a deploy. Returns the locked file; the lock
    /// is released when the file is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Locked`] if another deploy has the lock, and an error if the file
    /// cannot be opened.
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

    /// Returns the declaration the hosts run, and the serial of the declaration each responding
    /// host stores, as computed by [`running`]. It does not send a declaration to any host.
    ///
    /// The operator's kernel and all hosts of the address are asked concurrently for their
    /// stored declaration. If one has a declaration, `kernel` first declares the newest of them
    /// so it can reach the database's members, and then reads the newest event in the database.
    /// A database that does not respond, for example because too few of its hosts have a
    /// declaration to start it, is recorded as such. `kernel` then declares the running
    /// declaration, which it uses to route the command's later requests. Returns `None` if no
    /// declaration is stored, which is the case on the locket's first deploy.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Unreachable`] if neither any host nor the database responds, or if the
    /// database rejects the read, and the kernel's error if it rejects a declaration.
    pub(crate) async fn running(
        &self,
        local: &Local,
    ) -> Result<(Option<Running>, BTreeMap<Name, Option<u64>>)> {
        let kernel = &local.kernel;
        let id = self.seed().id();
        let (own, answers) = tokio::join!(stored(kernel, None), self.kept(kernel));
        let own = own.flatten();
        let (kept, serials) = running(&id, own.clone(), &answers, None);
        let Some(kept) = kept else {
            return Ok((None, serials));
        };
        route(kernel, &kept)?;
        let published = match published(local).await {
            Ok(published) => Some(published),
            Err(error) if answers.is_empty() || !error.is_transient() => {
                return Err(Refusal::Unreachable(error).into());
            }
            Err(_) => None,
        };
        let (running, serials) = running(&id, own, &answers, published);
        if let Some(running) = &running {
            route(kernel, running)?;
        }
        Ok((running, serials))
    }

    /// Returns the newest declaration, if any, that each host of the address that responds within
    /// [`ASKED`] stores.
    async fn kept(&self, kernel: &Kernel) -> BTreeMap<Name, Option<Signed>> {
        let asked = (self.address.hosts.iter())
            .map(|host| async move { Some((host.clone(), stored(kernel, Some(host)).await?)) });
        let answers = futures::future::join_all(asked).await;
        answers.into_iter().flatten().collect()
    }
}

/// Returns the newest declaration, if any, that the kernel of `host` stores, or `kernel` itself
/// if `host` is `None`. Returns `None` if the kernel does not respond within [`ASKED`].
pub(crate) async fn stored(kernel: &Kernel, host: Option<&Name>) -> Option<Option<Signed>> {
    let component = native::KERNEL;
    let request = Declared { after: None };
    let asked = kernel.request(&component, host, &component, request);
    let mut stored = tokio::time::timeout(ASKED, asked).await.ok()?.ok()?.value;
    Some(stored.pop().map(Signed::from))
}

/// The operator's kernel, and the database it runs as its native component `database`.
#[derive(Clone)]
pub(crate) struct Local {
    pub(crate) kernel: Kernel,
    database: Database,
}

impl Local {
    /// Returns the database as the operator accesses it.
    pub(crate) fn database(&self) -> database::Client {
        self.database.client(Principal::Operator)
    }
}

/// The newest event of `locket.declaration.v8` in the database: the published declaration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Published {
    /// The offset of the newest event; `None` if the topic is empty.
    pub(crate) after: Option<Offset>,
    /// The declaration in that event.
    pub(crate) signed: Option<Signed>,
}

/// Returns the current newest event of `locket.declaration.v8`, with its body, read through
/// `local`'s database within [`REACH`].
///
/// # Errors
///
/// Returns the database's error, which is transient if the database does not respond.
pub(crate) async fn published(local: &Local) -> std::result::Result<Published, database::Error> {
    let database = local.database();
    let declarations = Topic::<Envelope, database::Client>::from(database.clone());
    let newest = reached(declarations.newest()).await?;
    let after = newest.as_ref().map(|event| event.offset);
    let sealed = newest.and_then(|event| Some((event.value?, event.body?)));
    let Some((envelope, body)) = sealed else {
        return Ok(Published {
            after,
            signed: None,
        });
    };
    let read = async {
        let contents = database.read(&body.hash).await?;
        let chunks: Vec<Bytes> = contents
            .try_collect()
            .await
            .map_err(database::Error::Body)?;
        Ok(chunks.concat())
    };
    let body = reached(read).await?;
    Ok(Published {
        after,
        signed: Some(Signed { envelope, body }),
    })
}

/// Returns the declaration the hosts run, and the serial of the declaration (if any) each host in
/// `answers` stores.
///
/// Only declarations signed by the locket with id `id` are considered, in this order: `own`
/// (the operator kernel's), each host's in `answers`, then `published`'s. Each replaces the
/// current choice if it supersedes it. `published` is `None` if the database did not respond.
/// Returns `None` if there is no declaration.
pub(crate) fn running(
    id: &Id<Locket>,
    own: Option<Signed>,
    answers: &BTreeMap<Name, Option<Signed>>,
    published: Option<Published>,
) -> (Option<Running>, BTreeMap<Name, Option<u64>>) {
    let opened = |signed: Signed| Some((signed.open(id).ok()?, signed));
    let serials = answers.iter().map(|(host, signed)| {
        let opened = signed.clone().and_then(opened);
        (
            host.clone(),
            opened.map(|(declaration, _)| declaration.serial),
        )
    });
    let from_database =
        (published.as_ref()).and_then(|published| opened(published.signed.clone()?));
    let kept = own.into_iter().chain(answers.values().flatten().cloned());
    let newest = kept.filter_map(opened).chain(from_database);
    let newest = newest.fold(None, |newest: Option<(Declaration, Signed)>, next| {
        let serial = newest.as_ref().map(|(declaration, _)| declaration.serial);
        if next.0.supersedes(serial) {
            Some(next)
        } else {
            newest
        }
    });
    let running = newest.map(|(declaration, signed)| Running {
        signed,
        declaration,
        published,
    });
    (running, serials.collect())
}

/// Returns the value `locket.declaration.v8` must have for `running` to be published, given
/// `published`, the newest event of the topic read earlier: if `running` supersedes the
/// published declaration, that event's offset, or absent for an empty topic. Returns `None` if
/// the database already contains `running`, which is then published.
///
/// # Errors
///
/// Returns [`Refusal::Superseded`] if the database contains a different declaration that
/// `running` does not supersede.
pub(crate) fn after(
    id: &Id<Locket>,
    running: &Running,
    published: &Published,
) -> std::result::Result<Option<Expected>, Refusal> {
    let opened = published.signed.as_ref().map(|signed| signed.open(id));
    let opened = opened.and_then(std::result::Result::ok);
    if opened.as_ref() == Some(&running.declaration) {
        return Ok(None);
    }
    if !running
        .declaration
        .supersedes(opened.map(|opened| opened.serial))
    {
        return Err(Refusal::Superseded);
    }
    Ok(Some(Expected::of(published.after)))
}

/// Returns the one component of `declaration` that runs on `host` and exports `interface`, to
/// which the command sends its requests of that interface.
///
/// # Errors
///
/// Returns [`Refusal::Unexported`] if no component of `host` exports `interface`, and
/// [`Refusal::Exporters`] if several do: the command cannot tell which of them the operator
/// means, so it sends its request to none.
pub(crate) fn exporter<'d>(
    declaration: &'d Declaration,
    host: &Name,
    interface: &str,
) -> Result<&'d Name, Refusal> {
    let exports = |component: &Component| {
        (component.runs_on(host)) && component.instance.world.exports(interface)
    };
    let exporters: Vec<&Name> = (declaration.components.iter())
        .filter_map(|(name, component)| exports(component).then_some(name))
        .collect();
    match exporters[..] {
        [exporter] => Ok(exporter),
        [] => Err(Refusal::Unexported {
            host: host.clone(),
            interface: interface.to_owned(),
        }),
        _ => Err(Refusal::Exporters {
            host: host.clone(),
            interface: interface.to_owned(),
            exporters: exporters.into_iter().cloned().collect(),
        }),
    }
}

/// Declares `running` to `kernel`, which uses it to route the command's requests.
///
/// # Errors
///
/// Returns an error if the kernel rejects the declaration.
fn route(kernel: &Kernel, running: &Running) -> Result<()> {
    let Signed { envelope, body } = running.signed.clone();
    (kernel.declare(envelope, body))
        .map_err(|error| anyhow!(error).context("kernel rejected the declaration"))
}

/// Sends the signed declaration `signed` to all of `hosts` concurrently, retrying each with
/// backoff while it responds `retry`, for the duration `within` returns for that host. Returns
/// each host that accepted it, with the IP addresses of its kernel's endpoint from its response,
/// which lists them as text.
pub(crate) async fn hand(
    kernel: &Kernel,
    hosts: &[Name],
    signed: &Signed,
    within: impl Fn(&Name) -> Duration,
) -> BTreeMap<Name, Vec<IpAddr>> {
    let component = native::KERNEL;
    let request = Declare {
        envelope: signed.envelope.clone(),
        body: signed.body.clone(),
    };
    let handed = hosts.iter().map(|host| {
        let within = within(host);
        let message = || Message::from(request.clone());
        let handed = send(kernel, Some(host), &component, message, within);
        async move {
            let status = tokio::time::timeout(within, handed).await.ok()?.ok()?;
            let addresses = status.addresses.iter();
            let addresses = addresses.filter_map(|address| address.parse().ok());
            Some((host.clone(), addresses.collect()))
        }
    });
    let handed = futures::future::join_all(handed).await;
    handed.into_iter().flatten().collect()
}

/// Sends the request that `message` builds for each attempt to the component `component` on
/// the kernel of `host`, or on `kernel` itself if `host` is `None`, and returns the response,
/// [`retried`] for up to `within` while it is `retry`.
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
    let sender = native::KERNEL;
    let attempt = || async {
        let response = kernel
            .request::<R>(&sender, host, component, message())
            .await?;
        Ok(response.value)
    };
    retried(within, schema::Error::is_transient, attempt).await
}

/// Returns the result of `read`, a read of the database through its subscriptions, if it completes
/// within [`REACH`].
///
/// # Errors
///
/// Returns the error of `read`, or [`database::Error::Unavailable`] whose source is
/// [`Elapsed`](tokio::time::error::Elapsed) once [`REACH`] has passed.
pub(crate) async fn reached<T>(
    read: impl Future<Output = std::result::Result<T, database::Error>>,
) -> std::result::Result<T, database::Error> {
    match tokio::time::timeout(REACH, read).await {
        Ok(read) => read,
        Err(elapsed) => Err(database::Error::Unavailable(Box::new(elapsed))),
    }
}

/// Calls `operation`, such as a request or an append, and retries it after each of [`BACKOFF`]
/// while its error is `transient`, until the next wait would take the waits past `within`.
/// Returns its first other result. The bound is on the waits, not the attempts: a caller that
/// needs a deadline sets one.
///
/// # Errors
///
/// Returns the first error that is not transient, or the last error once the bound is reached.
pub(crate) async fn retried<T, E: fmt::Display, F>(
    within: Duration,
    transient: impl Fn(&E) -> bool,
    operation: impl FnMut() -> F,
) -> std::result::Result<T, E>
where
    F: Future<Output = std::result::Result<T, E>>,
{
    operation
        .retry(BACKOFF.with_total_delay(Some(within)))
        .sleep(tokio::time::sleep)
        .when(transient)
        .notify(|error, _| tracing::debug!("retrying: {error}"))
        .await
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeMap;

    use identity::{Locket, Seed};
    use schema::Name;
    use schema::database::{Expected, Offset};
    use schema::declaration::Declaration;
    use schema::interface;
    use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, SITE, declaration, root};

    use super::{Published, Running, Signed, after, exporter, running};
    use crate::Refusal;

    #[tokio::test(start_paused = true)]
    async fn a_request_answered_retry_is_sent_again_until_its_bound() {
        use std::sync::atomic::{AtomicU32, Ordering};

        let within = std::time::Duration::from_secs(10);
        let sent = AtomicU32::new(0);
        let started = tokio::time::Instant::now();
        let answered = super::retried(within, schema::Error::is_transient, || async {
            sent.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(schema::Error::Retry("busy".to_owned()))
        })
        .await;
        assert_matches!(answered, Err(schema::Error::Retry(_)));
        let waited = started.elapsed();
        let longest = std::time::Duration::from_secs(2);
        assert!(waited <= within && waited + longest > within, "{waited:?}");
        assert!(sent.load(Ordering::SeqCst) > 2);
        let rejected = AtomicU32::new(0);
        let answered = super::retried(within, schema::Error::is_transient, || async {
            rejected.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(schema::Error::Reject("refused".to_owned()))
        })
        .await;
        assert_matches!(answered, Err(schema::Error::Reject(_)));
        assert_eq!(rejected.load(Ordering::SeqCst), 1);
    }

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

    /// Returns a topic whose newest event, at offset 7, contains `signed`.
    fn published(signed: &Signed) -> Published {
        Published {
            after: Some(7.into()),
            signed: Some(signed.clone()),
        }
    }

    #[test]
    fn the_running_declaration_is_the_newest_the_kernel_a_host_or_the_database_stores() {
        let locket = locket();
        let [one, two, three] = [1, 2, 3].map(|serial| signed(serial, &locket));
        let answers = BTreeMap::from([
            (CLOUD, Some(one.1.clone())),
            (GUEST, Some(two.1.clone())),
            (LAPTOP, None),
        ]);
        let own = Some(one.1.clone());
        let id = locket.id();
        let (from_hosts, serials) = running(&id, own.clone(), &answers, Some(published(&one.1)));
        assert_eq!(from_hosts.map(|running| running.declaration), Some(two.0));
        let serials: Vec<Option<u64>> = serials.into_values().collect();
        assert_eq!(serials, [Some(1), Some(2), None]);
        let (from_database, _) = running(&id, own, &answers, Some(published(&three.1)));
        let expected = Running {
            signed: three.1.clone(),
            declaration: three.0.clone(),
            published: Some(published(&three.1)),
        };
        assert_eq!(from_database, Some(expected));
        let (from_kernel, _) = running(&id, Some(three.1), &answers, Some(published(&one.1)));
        assert_eq!(
            from_kernel.map(|running| running.declaration),
            Some(three.0)
        );
    }

    #[test]
    fn a_database_that_does_not_answer_leaves_the_newest_a_host_stores_running() {
        let locket = locket();
        let (declaration, one) = signed(1, &locket);
        let answers = BTreeMap::from([(CLOUD, Some(one.clone())), (GUEST, None), (LAPTOP, None)]);
        let (running, serials) = running(&locket.id(), None, &answers, None);
        let unread = Running {
            signed: one,
            declaration,
            published: None,
        };
        assert_eq!(running, Some(unread));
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
        let empty = Some(Published::default());
        let (running, serials) = running(&locket().id(), None, &answers, empty);
        assert_eq!(running, None);
        assert_eq!(serials, BTreeMap::from([(CLOUD, None)]));
    }

    #[test]
    fn a_publish_is_conditional_on_the_declaration_it_supersedes_and_refused_where_it_does_not() {
        let locket = locket();
        let id = locket.id();
        let [one, two] = [1, 2].map(|serial| signed(serial, &locket));
        let running = Running {
            signed: two.1.clone(),
            declaration: two.0,
            published: None,
        };
        let absent = after(&id, &running, &Published::default());
        assert_eq!(absent.ok(), Some(Some(Expected::Absent)));
        let at = after(&id, &running, &published(&one.1));
        assert_eq!(at.ok(), Some(Some(Expected::Newest(Offset::from(7)))));
        assert_eq!(after(&id, &running, &published(&two.1)).ok(), Some(None));
        let other = Declaration {
            hosts: BTreeMap::new(),
            ..running.declaration.clone()
        };
        let other = published(&Signed::sign(&other, &locket));
        assert_matches!(after(&id, &running, &other), Err(Refusal::Superseded));
    }

    #[test]
    fn a_request_goes_to_the_one_component_of_its_host_that_exports_its_interface() {
        let shell = interface::shell::SHELL;
        let mut declaration = declaration();
        let site = declaration
            .components
            .get_mut(&SITE)
            .expect("the app `site`");
        site.instance.world.exports.push(shell.to_owned());
        assert_matches!(exporter(&declaration, &CLOUD, shell), Ok(name) if *name == SITE);
        assert_matches!(
            exporter(&declaration, &LAPTOP, shell),
            Err(Refusal::Unexported { host, .. }) if host == LAPTOP
        );
        let blog = Name::from_static("blog");
        let other = declaration.components[&SITE].clone();
        declaration.components.insert(blog.clone(), other);
        assert_matches!(
            exporter(&declaration, &CLOUD, shell),
            Err(Refusal::Exporters { host, exporters, .. })
                if host == CLOUD && exporters == [blog, SITE]
        );
    }
}
