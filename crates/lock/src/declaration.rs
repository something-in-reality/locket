//! [`Declaration`]: a cluster's declaration and its resolutions, read together, held to each other,
//! and resolved onto every host under the root seed. [`Manifest::lock`] resolves what
//! `cluster.lock` lacks, writes it when it changed, and opens the declaration.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use identity::{Credential, Id, Name, Names, Root, Seed};
use nix::{FileSystemObject, FlakeRef};
use protocol::Topology;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::host::Host;
use crate::intake::Intake;
use crate::manifest::{self, CLUSTERS, Manifest};
use crate::placement::{self, SealedCopy};
use crate::resolution::{LOCK, Lock, Pin, PinName, Pins};
use crate::tree::Selections;

/// A cluster's declaration with its resolutions: `cluster.toml` and `cluster.lock`, read together
/// and resolved onto every host, with the infra directory it sits in.
///
/// A `Declaration` exists only if the declaration parses, its tree walks, every host composes, and
/// the resolutions cover it: an id for the cluster and every host, the log's host, and a pin for
/// every flake reference it names. Each [`Host`] holds what it composes, each secret it reads as
/// a copy sealed under the host's seed. [`Manifest::lock`] returns one.
///
/// # Examples
///
/// ```no_run
/// use std::collections::BTreeSet;
///
/// use identity::{Root, Seed};
/// use lock::{Manifest, Pin};
///
/// # async fn open() -> lock::Result<()> {
/// let root = Seed::<Root>::load("root.seed")?;
/// let declaration = Manifest::open("infra/clusters/dev")?
///     .lock(&root, &BTreeSet::new(), async |_, reference| Pin::resolve(reference).await)
///     .await?;
/// for host in declaration.hosts() {
///     println!("{} ({}): {} files", host.name(), host.platform(), host.files().len());
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    name: Name,
    id: Id<identity::Cluster>,
    log: Id<identity::Host>,
    nixpkgs: Pin,
    belmont: Pin,
    state_version: String,
    topology: Topology,
    hosts: BTreeMap<Name, Host>,
    directory: FileSystemObject,
}

impl Declaration {
    /// Returns the cluster `manifest` declares with its resolutions `lock`, under `root`: resolves
    /// every host, and seals each secret a host reads under the host's seed.
    fn new(manifest: Manifest, lock: Lock, root: &Seed<Root>) -> Result<Self> {
        let cluster = root.child(&manifest.name);
        let mut plaintexts: BTreeMap<String, Zeroizing<Vec<u8>>> = BTreeMap::new();
        let hosts = manifest.hosts(
            |name| lock.hosts[name],
            |host, source, associated_data| {
                if !plaintexts.contains_key(source) {
                    let opened = source.parse::<Intake>()?.open(root, &manifest.directory)?;
                    plaintexts.insert(source.to_owned(), opened);
                }
                let seed = cluster.child(host);
                Ok(SealedCopy {
                    sealed: seed.seal(&associated_data.map(str::as_bytes), &plaintexts[source]),
                    associated_data: associated_data.map(str::to_owned),
                })
            },
        )?;
        let document = &manifest.document;
        let ids = hosts
            .iter()
            .map(|(name, host)| (name.clone(), host.id))
            .collect();
        Ok(Declaration {
            nixpkgs: lock.pins[&document.nixpkgs().to_string()].clone(),
            belmont: lock.pins[&document.cluster.belmont.to_string()].clone(),
            state_version: document.cluster.state_version.clone(),
            topology: Topology::new(ids, document.roles.clone())?,
            name: manifest.name,
            id: lock.cluster,
            log: lock.log,
            hosts,
            directory: manifest.directory,
        })
    }

    /// Returns the cluster's name.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the cluster's id.
    #[must_use]
    pub fn id(&self) -> Id<identity::Cluster> {
        self.id
    }

    /// Returns the belmont pin: the belmont that evaluates the declaration.
    #[must_use]
    pub fn belmont(&self) -> &Pin {
        &self.belmont
    }

    /// Returns the nixpkgs pin.
    #[must_use]
    pub fn nixpkgs(&self) -> &Pin {
        &self.nixpkgs
    }

    /// Returns the NixOS release the hosts' state follows, their `system.stateVersion`.
    #[must_use]
    pub fn state_version(&self) -> &str {
        &self.state_version
    }

    /// Returns every host, in the order of their names.
    pub fn hosts(&self) -> impl Iterator<Item = &Host> {
        self.hosts.values()
    }

    /// Returns the host `name`.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownHost`] when the cluster declares no such host.
    pub fn host(&self, name: &Name) -> Result<&Host> {
        self.hosts.get(name).ok_or_else(|| Error::UnknownHost {
            cluster: self.name.clone(),
            host: name.clone(),
        })
    }

    /// Returns the builder that builds `host`'s system: the first builder whose own platform is
    /// the host's, else the first builder, which builds it under emulation. `None` when the
    /// cluster declares no builder.
    #[must_use]
    pub fn builder(&self, host: &Host) -> Option<&Host> {
        manifest::builder(self.topology.roles(), host.platform, |name| {
            self.hosts[name].platform
        })
        .map(|name| &self.hosts[name])
    }

    /// Returns the cluster's topology: each host's name and id, and the hosts of each role.
    #[must_use]
    pub fn topology(&self) -> &Topology {
        &self.topology
    }

    /// Returns the infra directory the cluster sits in, less what its ignore files exclude, as it
    /// was read with the declaration.
    #[must_use]
    pub fn directory(&self) -> &FileSystemObject {
        &self.directory
    }

    /// Mints the credential `host` boots with, under `root`, naming the log's host
    /// `cluster.lock` pins.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `root` is other than the root the cluster was locked under.
    pub fn credential(&self, root: &Seed<Root>, host: &Host) -> Result<Credential> {
        let derived = root.child(&self.name).id();
        if derived != self.id {
            return Err(Error::Root {
                locked: self.id,
                derived,
            });
        }
        let names = Names {
            cluster: self.name.clone(),
            host: host.name.clone(),
        };
        Ok(Credential::new(root, names, self.log))
    }
}

impl Manifest {
    /// Resolves the declaration under `root`, writes `cluster.lock` when its resolutions changed,
    /// and returns the cluster with every host resolved, as Cargo resolves and writes
    /// `Cargo.lock`.
    ///
    /// Every id derives from `root`. Each pin `cluster.lock` holds is kept, unless `update` names
    /// it; a pin `update` names or `cluster.lock` lacks is resolved with `resolve`. The log's host
    /// is the one the first resolution pins. Each secret a host reads is opened under `root` and
    /// sealed under the host's seed as the host resolves; sealing is deterministic, so an
    /// unchanged secret seals to unchanged bytes.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `cluster.lock` records the cluster under another root,
    /// [`Error::LogMoved`] when `[roles] log` names another host than `cluster.lock` pins,
    /// [`Error::Declared`] when a selection fails to walk, a host fails to compose or an intake
    /// fails to open under `root`, [`Error::Io`] when a file fails to read or write, whatever
    /// `resolve` refuses, and [`Error::Version`] and [`Error::Toml`] when `cluster.lock` fails to
    /// read.
    pub async fn lock<E: From<Error>>(
        self,
        root: &Seed<Root>,
        update: &BTreeSet<PinName>,
        resolve: impl AsyncFn(PinName, &FlakeRef) -> Result<Pin, E>,
    ) -> Result<Declaration, E> {
        let cluster = root.child(&self.name);
        let locked = Lock::read(&self.dir)?;
        if let Some(locked) = &locked
            && locked.cluster != cluster.id()
        {
            return Err(Error::Root {
                locked: locked.cluster,
                derived: cluster.id(),
            }
            .into());
        }
        let mut pins = Pins::new();
        for (name, reference) in self.document.pins() {
            let key = reference.to_string();
            let kept = locked
                .as_ref()
                .and_then(|locked| locked.pins.get(&key))
                .filter(|_| !update.contains(&name));
            let pin = match kept {
                Some(pin) => pin.clone(),
                None => resolve(name, &reference).await?,
            };
            pins.insert(key, pin);
        }
        let hosts: BTreeMap<Name, Id<identity::Host>> = self
            .document
            .nixos
            .hosts
            .keys()
            .map(|host| (host.clone(), cluster.child(host).id()))
            .collect();
        let declared = &self.document.roles.log;
        let log = match &locked {
            Some(locked) if locked.log != hosts[declared] => {
                let pinned = locked
                    .hosts
                    .iter()
                    .find(|(_, id)| **id == locked.log)
                    .map_or_else(|| locked.log.to_string(), |(name, _)| format!("`{name}`"));
                return Err(Error::LogMoved {
                    pinned,
                    declared: declared.clone(),
                }
                .into());
            }
            Some(locked) => locked.log,
            None => hosts[declared],
        };
        let lock = Lock {
            cluster: cluster.id(),
            log,
            pins,
            hosts,
        };
        let mut manifest = self;
        if locked.as_ref() != Some(&lock) {
            let text = lock.to_string();
            fs_err::write(manifest.dir.join(LOCK), &text).map_err(Error::from)?;
            let relative = Path::new(CLUSTERS).join(manifest.name.as_str()).join(LOCK);
            write_within(&mut manifest.directory, &relative, text.into_bytes());
        }
        Ok(Declaration::new(manifest, lock, root)?)
    }
    /// Resolves every host the declaration holds: its id is the one `id` returns, and each copy it
    /// receives is the one `copy` returns for the host, the intake's source, and the associated
    /// data it is sealed with.
    fn hosts(
        &self,
        id: impl Fn(&Name) -> Id<identity::Host>,
        mut copy: impl FnMut(&Name, &str, [&str; 2]) -> Result<SealedCopy>,
    ) -> Result<BTreeMap<Name, Host>> {
        let selections = self.walk()?;
        self.document
            .nixos
            .hosts
            .keys()
            .map(|name| {
                let mut copy =
                    |source: &str, associated_data: [&str; 2]| copy(name, source, associated_data);
                let host = self.host(&selections, name, id(name), &mut copy)?;
                Ok((name.clone(), host))
            })
            .collect()
    }

    /// Resolves the host `name`, with its id `id`, from the walked `selections`: its roles, what
    /// its selections compose, and its users.
    fn host(
        &self,
        selections: &Selections,
        name: &Name,
        id: Id<identity::Host>,
        copy: &mut impl FnMut(&str, [&str; 2]) -> Result<SealedCopy>,
    ) -> Result<Host> {
        let document = &self.document;
        let declared = &document.nixos.hosts[name];
        let files = placement::files(name, declared, selections, copy)?;
        let roles = document.roles(name);
        let (mut modules, mut packages) = (Vec::new(), BTreeSet::new());
        for selected in declared.selected() {
            let selection = &selections[(selected.root, selected.name)];
            modules.extend(selection.modules.iter().cloned());
            packages.extend(selection.packages.iter().cloned());
        }
        Ok(Host {
            name: name.clone(),
            id,
            platform: declared.architecture.platform(),
            roles,
            modules,
            packages,
            users: declared.users.clone(),
            files,
        })
    }
}

/// Sets the regular file `contents` at `relative`, below `directory`, whose directories exist.
fn write_within(directory: &mut FileSystemObject, relative: &Path, contents: Vec<u8>) {
    let mut entries = directory;
    for name in relative.parent().into_iter().flat_map(Path::iter) {
        let FileSystemObject::Directory(children) = entries else {
            return;
        };
        let Some(child) = children.get_mut(name) else {
            return;
        };
        entries = child;
    }
    if let (FileSystemObject::Directory(children), Some(name)) = (entries, relative.file_name()) {
        children.insert(
            name.to_owned(),
            FileSystemObject::Regular {
                executable: false,
                contents,
            },
        );
    }
}
