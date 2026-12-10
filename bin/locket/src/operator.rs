//! The operator on a machine: the [`Machine`] the command runs on, where it finds a locket
//! ([`Within`]), how it reaches one ([`Address`]), and its kernel ([`Operator`]), which learns the
//! declaration [`Running`].
//!
//! The operator's kernel keeps its blob store in memory for every subcommand, so any number of
//! commands run at once; a deploy alone takes the lock of the locket's state ([`Operator::lock`]),
//! one deploy at a time.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use identity::{Id, Locket, RelayUrl, Root, Seed};
use kernel::{Directories, Kernel, Proc, Room};
use log::Offset;
use manifest::HostFile;
use schema::Name;
use schema::declaration::{Component, Declaration, Signed};
use schema::kernel::Declared as Kept;
use schema::native;

use crate::Release;
use crate::deploy::Refusal;
use crate::files::Directory;
use crate::nix::Nix;

/// How long each host is given to answer which declaration it keeps.
const ASKED: Duration = Duration::from_secs(10);

/// How long the log is read again while it does not answer.
const REACH: Duration = Duration::from_secs(30);

/// The file of a locket's state whose lock a deploy holds.
const LOCK: &str = "lock";

/// Returns the builder of the operator's kernel of the locket named, whose key is the seed given,
/// running the components given, in the directories given, its endpoint bound on the locket's
/// relay where it states one.
pub type Kernels = Arc<
    dyn Fn(
            Name,
            Seed<Locket>,
            Option<RelayUrl>,
            BTreeMap<Name, Component>,
            Directories,
        ) -> BoxFuture<'static, Result<kernel::Builder>>
        + Send
        + Sync,
>;

/// The machine the command runs on: its name and platform, its programs, the directories of the
/// operator's kernels, the release the command is installed with, and how a kernel is made on it.
/// A test replaces each.
#[derive(Clone)]
pub struct Machine {
    /// Its name: the first label of its node name, in lower case.
    pub name: String,
    /// Nix's system of it: `aarch64-darwin`.
    pub system: String,
    /// Runs its programs: `nix`, `nix-store`, `sudo`.
    pub proc: Arc<dyn Proc>,
    /// The directories of the operator's kernels: a path a `filesystem` grant names is under
    /// `root`, and each locket's state is `state/<locket>`.
    pub directories: Directories,
    /// The release.
    pub release: Release,
    /// Makes the operator's kernel.
    pub kernels: Kernels,
}

impl Machine {
    /// Returns the machine this process runs on, with the release `release`, the state of its
    /// kernels under `state`: its programs run as the kernel's `proc` runs them, and its kernel's
    /// endpoint is on iroh.
    #[must_use]
    pub fn this(release: Release, state: PathBuf) -> Machine {
        let uname = rustix::system::uname();
        let nodename = uname.nodename().to_string_lossy();
        let name = nodename.split('.').next().unwrap_or_default();
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            os => os,
        };
        let kernels: Kernels = Arc::new(|name, seed, relay, components, directories| {
            async move {
                let endpoint = net::Endpoint::builder(seed.endpoint_key())
                    .relay(relay)
                    .alpns(kernel::ALPNS)
                    .bind()
                    .await?;
                Ok(Kernel::operator(
                    name,
                    seed,
                    components,
                    endpoint,
                    directories,
                ))
            }
            .boxed()
        });
        Machine {
            name: name.to_ascii_lowercase(),
            system: format!("{}-{os}", std::env::consts::ARCH),
            proc: Arc::new(kernel::SystemProc),
            directories: Directories {
                root: "/".into(),
                state,
            },
            release,
            kernels,
        }
    }

    /// Returns nix, as the machine runs it.
    pub(crate) fn nix(&self) -> Nix<'_> {
        Nix {
            proc: &*self.proc,
            root: &self.directories.root,
        }
    }

    /// Returns this machine's host file, which its system installs at
    /// [`HostFile::PATH`] under the kernel's root; `None` where the machine is no host.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Manifest`] where the host file does not parse, and an error where it
    /// does not read.
    fn host_file(&self) -> Result<Option<HostFile>> {
        let relative = Path::new(HostFile::PATH)
            .strip_prefix("/")
            .expect("the host file's path is absolute");
        let path = self.directories.root.join(relative);
        let text = identity::file::optional(std::fs::read_to_string(&path))
            .with_context(|| format!("failed to read `{}`", path.display()))?;
        let Some(text) = text else {
            return Ok(None);
        };
        Ok(Some(text.parse().map_err(Refusal::Manifest)?))
    }
}

impl std::fmt::Debug for Machine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Machine")
            .field("name", &self.name)
            .field("system", &self.system)
            .field("directories", &self.directories)
            .field("release", &self.release)
            .finish_non_exhaustive()
    }
}

/// Where a command finds the locket: the directory it runs in, the current one or the one `-C`
/// names, each absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Within {
    /// The current directory. `deploy`, `diff` and `cost` read the locket's files in it or the
    /// nearest directory above it that holds them; `status`, `logs` and `ssh` read this machine's
    /// file, as the host's system installs it.
    Current(PathBuf),
    /// The directory `-C` names. Every command reads the locket's files in it or the nearest
    /// directory above it that holds them.
    Named(PathBuf),
}

/// The locket's files, opened, and the locket the command acts on.
#[derive(Debug, Clone)]
pub struct Opened {
    /// The locket's directory and its files.
    pub directory: Directory,
    /// The locket.
    pub locket: manifest::Locket,
}

impl Opened {
    /// Returns the locket's seed, which `root` derives by its name.
    #[must_use]
    pub fn seed(&self, root: &Seed<Root>) -> Seed<Locket> {
        root.child(&self.locket.name)
    }

    /// Returns the files of `directory`, whose lockets' files nix read as `lockets`, and the
    /// locket `locket` of them, or the one they state.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Directory::read`], and [`Refusal::Manifest`] where the files
    /// state no such locket.
    pub fn read(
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
    /// Returns the directory of the locket's files: the nearest of the directory and those above
    /// it that holds them, or the directory itself.
    #[must_use]
    pub fn files(&self) -> &Path {
        let path = match self {
            Within::Current(path) | Within::Named(path) => path,
        };
        Directory::nearest(path).unwrap_or(path)
    }

    /// Returns the files of the locket `locket`, or the one they state, as nix reads the lockets'
    /// files on `machine` and evaluates no host.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Nix`] where nix refuses the files, and the errors of [`Opened::read`].
    pub async fn opened(&self, machine: &Machine, locket: Option<&Name>) -> Result<Opened> {
        let directory = self.files();
        let lockets = machine
            .nix()
            .lockets(directory)
            .await
            .map_err(Refusal::Nix)?;
        Opened::read(directory, &lockets, locket)
    }

    /// Returns what `status`, `logs` and `ssh` reach the locket `locket` by: where `-C` names
    /// the locket's files, the files; else `machine`'s host file.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Within::opened`] where `-C` names the files; else
    /// [`Refusal::Unfound`] where the machine is no host of a locket, [`Refusal::Foreign`] where
    /// `locket` is another, and the errors of reading the host file.
    pub async fn address(&self, machine: &Machine, locket: Option<&Name>) -> Result<Address> {
        if let Within::Named(_) = self {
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
pub struct Address {
    /// The locket's name.
    pub locket: Name,
    /// The locket's relay; `None` for iroh's alone.
    pub relay: Option<RelayUrl>,
    /// The hosts asked for the declaration each keeps.
    pub hosts: Vec<Name>,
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

/// The declaration the hosts run.
#[derive(Debug, Clone)]
pub struct Running {
    /// The declaration, signed.
    pub signed: Signed,
    /// What it declares.
    pub declaration: Declaration,
    /// Its event's offset on `locket:declaration`; `None` where the log holds none and the kernel
    /// keeps it.
    pub offset: Option<Offset>,
}

/// The operator of one locket on a machine: the key, how the locket is reached, and the machine.
#[derive(Debug)]
pub struct Operator {
    root: Seed<Root>,
    address: Address,
    machine: Machine,
}

impl Operator {
    /// Returns the operator of the locket `address` reaches, whose key is `root`, on `machine`.
    #[must_use]
    pub fn new(root: &Seed<Root>, address: Address, machine: Machine) -> Operator {
        let root = Seed::from_words(&root.words()).expect("a key's words are the key");
        Operator {
            root,
            address,
            machine,
        }
    }

    /// Returns the locket's seed, which the key derives by its name.
    #[must_use]
    pub fn seed(&self) -> Seed<Locket> {
        self.root.child(&self.address.locket)
    }

    /// Returns what the operator reaches the locket by.
    #[must_use]
    pub fn address(&self) -> &Address {
        &self.address
    }

    /// Returns the machine.
    #[must_use]
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    /// Returns the directories of the operator's kernel of the locket: its state that of the
    /// locket's name.
    fn directories(&self) -> Directories {
        let directories = &self.machine.directories;
        Directories {
            root: directories.root.clone(),
            state: directories.state.join(self.address.locket.as_str()),
        }
    }

    /// Starts the operator's kernel, running `components` of the release, each directory their
    /// `filesystem` grants name made under its root. Its blob store is in memory, and it takes no
    /// lock.
    ///
    /// # Errors
    ///
    /// Returns the errors of making a granted directory, of the endpoint and of the kernel.
    pub async fn kernel(&self, components: BTreeMap<Name, Component>) -> Result<Kernel> {
        let granted = components.values();
        for path in granted.flat_map(|component| component.grants.filesystem.keys()) {
            let directory = self
                .machine
                .directories
                .root
                .join(path.trim_start_matches('/'));
            std::fs::create_dir_all(&directory)
                .with_context(|| format!("failed to make `{}`", directory.display()))?;
        }
        let name = self.address.locket.clone();
        let relay = self.address.relay.clone();
        let made = (self.machine.kernels)(name, self.seed(), relay, components, self.directories());
        let builder = made.await.context("failed to bind the endpoint")?;
        let builder = builder
            .release(&self.machine.release.components)
            .room(Room::Memory);
        builder.start().await.context("failed to start the kernel")
    }

    /// Takes the lock of the locket's state, which a deploy holds while it runs; returns the
    /// file, which holds the lock until it is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Locked`] where another deploy holds it, and an error where the file
    /// does not open.
    pub fn lock(&self) -> Result<std::fs::File> {
        let state = self.directories().state;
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
    /// keeps: each host of the address is asked, at once, for the one it keeps, and the newest the
    /// locket signed is handed to `kernel`; then the running one is the log's newest, or else the
    /// one the kernel keeps. `None` where the kernel keeps none: the locket's first deploy.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Unreachable`] where the kernel keeps a declaration and the log does not
    /// answer, and the kernel's refusal of the declaration a host keeps.
    pub async fn running(
        &self,
        kernel: &Kernel,
    ) -> Result<(Option<Running>, BTreeMap<Name, Option<u64>>)> {
        let id = self.seed().id();
        let component = Name::from_static(native::KERNEL);
        let asked = self.address.hosts.iter().map(|host| {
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
                let serial = signed.as_ref().and_then(|signed| signed.open(&id).ok());
                (host.clone(), serial.map(|declaration| declaration.serial))
            })
            .collect();
        let answered = answers.into_iter().filter_map(|(_, signed)| signed);
        if let Some((signed, declaration)) = newest(answered, &id) {
            let held = kernel.declaration().map(|held| held.serial);
            if held.is_none_or(|held| held < declaration.serial) {
                kernel.declare(signed).map_err(|error| {
                    anyhow!(error).context("the kernel refused the declaration")
                })?;
            }
        }
        let Some(kept) = kernel.declaration() else {
            return Ok((None, serials));
        };
        let declarations = kernel.log().topic::<Signed>();
        let published = reached(|| declarations.newest())
            .await
            .map_err(Refusal::Unreachable)?;
        let newest = published.and_then(|event| {
            let signed = event.value?;
            let declaration = signed.open(&id).ok()?;
            Some(Running {
                signed,
                declaration,
                offset: Some(event.offset),
            })
        });
        let running = match newest {
            Some(running) => running,
            None => Running {
                signed: Signed::sign(&kept, &self.seed()),
                declaration: (*kept).clone(),
                offset: None,
            },
        };
        Ok((Some(running), serials))
    }
}

/// Returns the newest of `answers` the locket whose id is `id` signed, with what it declares.
fn newest(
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

/// Returns what `read` returns once it is not a transient error of the log, reading again for
/// [`REACH`].
///
/// # Errors
///
/// Returns the log's error that is not transient, or the last one once [`REACH`] has passed.
pub(crate) async fn reached<T, F>(read: impl FnMut() -> F) -> std::result::Result<T, log::Error>
where
    F: Future<Output = std::result::Result<T, log::Error>>,
{
    use backon::Retryable as _;
    let deadline = tokio::time::Instant::now() + REACH;
    let backoff = backon::ExponentialBuilder::new()
        .with_min_delay(Duration::from_millis(50))
        .with_max_delay(Duration::from_secs(2))
        .without_max_times();
    read.retry(backoff)
        .when(|error: &log::Error| error.is_transient() && tokio::time::Instant::now() < deadline)
        .await
}

#[cfg(test)]
mod tests {
    use schema::test::{LOCKET, declaration};

    use super::*;

    // The newest declaration the hosts keep is the one of the highest serial the locket's key
    // signed; one another key signed is passed over.
    #[test]
    fn the_newest_declaration_kept_is_the_highest_serial_the_locket_signed() {
        let root = Seed::<Root>::generate();
        let locket = root.child(&LOCKET);
        let other = Seed::<Root>::generate().child(&LOCKET);
        let at = |serial: u64, seed: &Seed<Locket>| {
            Signed::sign(
                &Declaration {
                    serial,
                    ..declaration()
                },
                seed,
            )
        };
        let answers = [
            at(2, &locket),
            at(9, &other),
            at(3, &locket),
            at(1, &locket),
        ];
        let (_, declaration) = newest(answers, &locket.id()).expect("a declaration");
        assert_eq!(declaration.serial, 3);
        assert!(newest([at(4, &other)], &locket.id()).is_none());
    }

    // The files reach their locket by asking each host they state; a host reaches its locket by
    // its file, asking itself.
    #[test]
    fn a_host_s_host_file_asks_itself() {
        let relay: RelayUrl = "https://relay.example.org/".parse().expect("a relay");
        let file = HostFile {
            locket: Name::from_static("home"),
            host: Name::from_static("laptop"),
            relay: Some(relay.clone()),
        };
        assert_eq!(
            Address::from(file),
            Address {
                locket: Name::from_static("home"),
                relay: Some(relay),
                hosts: vec![Name::from_static("laptop")],
            }
        );
    }
}
