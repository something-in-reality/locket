//! The operator on a [`Machine`]. [`Within`] finds a locket, [`Address`] reaches it, and
//! [`Operator`] runs the operator's kernel, which reads the hosts and the database to find the
//! [`Running`] declaration ([`running`]). Only [`hand`] sends a declaration to a host.
//!
//! A request from the operator's kernel ([`send`]) and a database operation are retried with
//! backoff while their error is transient ([`retried`]). A read of the database has [`REACH`] to
//! complete ([`reached`]).
//!
//! The operator's kernel keeps none of the database, which it calls on its host ([`Local`]), so any
//! number of commands can run at once. Only a deploy takes the lock on the locket's state
//! ([`Operator::lock`]), so one deploy runs at a time.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use backon::{ExponentialBuilder, Retryable as _};
use identity::{Locket, RelayUrl, Root, Seed};
use kernel::{Directories, Kernel, Message};
use manifest::HostFile;
use parking_lot::Mutex;
use schema::database::{Position, Topic};
use schema::declaration::{Component, Declaration, Envelope, Signed};
use schema::kernel::{Declare, Declared};
use schema::{Name, Request, native};
use simulation::vendors::Read;

use crate::Refusal;
use crate::files::Directory;
use crate::{Machine, OperatorKernel};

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

/// The file in a locket's state that holds its last [`Observation`](crate::observation::Observation).
const OBSERVED: &str = "observed";

/// Where a command finds the locket: the directory passed with `-C`, otherwise the working
/// directory. The command that reads it resolves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Within {
    /// The directory passed with `-C`, as typed. `deploy` and `diff` read the locket's files
    /// from it (otherwise from the working directory), or from the nearest directory above
    /// that contains them. `status` reads the files from it if it is given,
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

    /// Returns the locket's files, as read by nix on `machine` without evaluating any host.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Nix`] if nix rejects the files, and the errors of [`Directory::read`].
    pub(crate) async fn opened(&self, machine: &Machine) -> Result<Directory> {
        let directory = self.files()?;
        let locket = machine.nix().locket(&directory).await;
        Directory::read(&directory, locket.map_err(Refusal::Nix)?)
    }

    /// Returns the address `status` uses to reach the locket: from the locket's
    /// files if `-C` is given, otherwise from `machine`'s host file.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Within::opened`] if `-C` is given. Otherwise returns
    /// [`Refusal::Unfound`] if the machine is not a host of any locket, and the errors of reading
    /// the host file.
    pub(crate) async fn address(&self, machine: &Machine) -> Result<Address> {
        if self.named.is_some() {
            return Ok(Address::from(&self.opened(machine).await?.files.locket));
        }
        Ok(machine.host_file()?.ok_or(Refusal::Unfound)?.into())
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

/// The declaration the hosts run: the newest declaration signed by the locket that a host, the
/// operator's kernel or the database has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Running {
    /// The signed declaration.
    pub(crate) signed: Signed,
    /// The opened declaration.
    pub(crate) declaration: Declaration,
    /// The newest event of `locket.declaration.v1` in the database when it was read; `None` if the
    /// database did not respond.
    pub(crate) published: Option<Published>,
}

/// The newest event of `locket.declaration.v1` in the database: the declaration that the kernel of
/// the database's host published last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Published {
    /// The position of the newest event; `None` if the topic is empty.
    pub(crate) after: Option<Position>,
}

/// Returns the current newest event of `locket.declaration.v1`, read through `local`'s database
/// within [`REACH`].
///
/// # Errors
///
/// Returns the database's error, which is transient if the database does not respond.
pub(crate) async fn published(local: &Local) -> schema::Result<Published> {
    let declarations = Topic::<Envelope, _>::from(local.database());
    let newest = reached(declarations.newest()).await?;
    let after = newest.map(|event| event.position);
    Ok(Published { after })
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

    /// Starts the operator's kernel running `components` of the release. The kernel takes no lock.
    ///
    /// # Errors
    ///
    /// Returns the errors of the machine's release and directories, of the endpoint and of the
    /// kernel.
    pub(crate) async fn kernel(&self, components: BTreeMap<Name, Component>) -> Result<Local> {
        let release = self.machine.release.clone()?;
        let directories = self.directories()?;
        let kernel = OperatorKernel {
            locket: self.address.locket.clone(),
            seed: self.seed(),
            relay: self.address.relay.clone(),
            components,
            directories,
        };
        let bound = self.machine.kernels.bind(kernel).await;
        let builder = bound.context("failed to bind the endpoint")?;
        let reads = Arc::<Mutex<Vec<Read>>>::default();
        let builder = builder.release(&release.components).reads({
            let reads = Arc::clone(&reads);
            move |read| {
                let read = Read::new(read.uri.to_string(), read.status, &read.body);
                reads.lock().push(read);
            }
        });
        let kernel = builder
            .start()
            .await
            .context("failed to start the kernel")?;
        Ok(Local { kernel, reads })
    }

    /// Returns the path of the file that holds the locket's last
    /// [`Observation`](crate::observation::Observation) on the machine.
    ///
    /// # Errors
    ///
    /// Returns [`Unset::State`](crate::machine::Unset::State) if the machine has no state
    /// directory configured.
    pub(crate) fn observed(&self) -> Result<PathBuf> {
        Ok(self.directories()?.state.join(OBSERVED))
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
    /// so it can reach the database, and then reads the newest event in the database.
    /// A database that does not respond, for example because its host lost its disk and so has no
    /// declaration, is recorded as such. `kernel` then declares the running
    /// declaration, which it uses to deliver the command's later requests. Returns `None` if no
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
        let (own, answers) = tokio::join!(stored(kernel, None), self.kept(kernel));
        let own = own.flatten();
        let (kept, serials) = running(own.clone(), &answers, None);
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
        let (running, serials) = running(own, &answers, published);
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
    Some(stored.pop())
}

/// The operator's kernel, and the database as it reaches it.
#[derive(Debug)]
pub(crate) struct Local {
    pub(crate) kernel: Kernel,
    reads: Arc<Mutex<Vec<Read>>>,
}

impl Local {
    /// Returns each response that a component of the kernel has read from the internet, in order.
    pub(crate) fn reads(&self) -> Vec<Read> {
        self.reads.lock().clone()
    }

    /// Returns the database as the operator accesses it.
    pub(crate) fn database(&self) -> kernel::Database {
        self.kernel.database(&native::KERNEL)
    }
}

/// Returns the declaration the hosts run, and the serial of the declaration (if any) each host in
/// `answers` stores: the newest of `own`, the operator's kernel's, and those of `answers`.
/// `published` is `None` if the database did not respond. Returns `None` if there is no declaration.
pub(crate) fn running(
    own: Option<Signed>,
    answers: &BTreeMap<Name, Option<Signed>>,
    published: Option<Published>,
) -> (Option<Running>, BTreeMap<Name, Option<u64>>) {
    let serials = answers.iter().map(|(host, signed)| {
        let serial = signed.as_ref().map(|signed| signed.envelope.serial);
        (host.clone(), serial)
    });
    let kept = own.into_iter().chain(answers.values().flatten().cloned());
    let newest = kept.reduce(|newest, next| {
        let newer = next.envelope.newer(&newest.envelope);
        if newer { next } else { newest }
    });
    let running = newest.and_then(|signed| {
        Some(Running {
            declaration: signed.read().ok()?,
            signed,
            published,
        })
    });
    (running, serials.collect())
}

/// Declares `running` to `kernel`, which uses it to deliver the command's requests.
///
/// # Errors
///
/// Returns an error if the kernel rejects the declaration.
fn route(kernel: &Kernel, running: &Running) -> Result<()> {
    (kernel.declare(running.signed.clone()))
        .map_err(|error| anyhow!(error).context("kernel rejected the declaration"))
}

/// Sends the signed declaration `signed` to all of `hosts` concurrently, retrying each with
/// backoff while it responds `retry`, for the duration `within` returns for that host. Returns
/// each host that accepted it.
pub(crate) async fn hand(
    kernel: &Kernel,
    hosts: &[Name],
    signed: &Signed,
    within: impl Fn(&Name) -> Duration,
) -> BTreeSet<Name> {
    let component = native::KERNEL;
    let request = Declare {
        declarations: vec![signed.clone()],
    };
    let handed = hosts.iter().map(|host| {
        let within = within(host);
        let message = || Message::from(request.clone());
        let handed = send(kernel, Some(host), &component, message, within);
        async move {
            tokio::time::timeout(within, handed).await.ok()?.ok()?;
            Some(host.clone())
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

/// Returns the result of `read`, a read of the database, if it completes within [`REACH`].
///
/// # Errors
///
/// Returns the error of `read`, or [`schema::Error::Retry`] once [`REACH`] has passed.
pub(crate) async fn reached<T>(read: impl Future<Output = schema::Result<T>>) -> schema::Result<T> {
    match tokio::time::timeout(REACH, read).await {
        Ok(read) => read,
        Err(_) => Err(schema::Error::Retry(format!("no answer in {REACH:?}"))),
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
}
