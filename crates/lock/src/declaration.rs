//! [`Declaration`]: a cluster's declaration and its resolutions, read together, held to each other,
//! and resolved onto every host. Opening one checks coverage; [`Manifest::lock`] writes the
//! resolutions it opens.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use identity::{Bootstrap, Credential, EndpointId, Id, Name, Names, Root, Sealed, Seed};
use nix::FlakeRef;
use protocol::Topology;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::host::Host;
use crate::intake::Intake;
use crate::manifest::{Manifest, Roles};
use crate::placement::{self, SealedCopy};
use crate::resolution::{LOCK, Lock, Pin, Pins};
use crate::role::{Builder, Inputs, Role};
use crate::tree::Selections;

/// The directory below a cluster's directory that holds its sealed copies, one directory per host.
const SECRETS: &str = "secrets";

/// A cluster's declaration with its resolutions: `cluster.toml` and `cluster.lock`, read together
/// and resolved onto every host.
///
/// A `Declaration` exists only if the declaration parses, its tree walks, every host composes, and
/// the resolutions cover it: an id for the cluster and every host, a pin for every flake reference
/// it names, and a sealed copy for every secret each host receives. Each [`Host`] holds what it
/// composes.
///
/// # Examples
///
/// ```no_run
/// use lock::Declaration;
///
/// let declaration = Declaration::open("infra/clusters/dev")?;
/// for host in declaration.hosts() {
///     println!("{} ({}): {} files", host.name(), host.platform(), host.files().len());
/// }
/// # Ok::<(), lock::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    name: Name,
    id: Id<identity::Cluster>,
    operators: Vec<EndpointId>,
    nixpkgs: Pin,
    belmont: Pin,
    state_version: String,
    roles: Roles,
    hosts: BTreeMap<Name, Host>,
}

impl Declaration {
    /// Reads the cluster at `dir`, `<infra>/clusters/<name>`, holds its resolutions to its
    /// declaration, and resolves every host.
    ///
    /// # Errors
    ///
    /// Whatever [`Manifest::open`] and [`Lock::read`] refuse, [`Error::NoLock`] when the cluster has
    /// no `cluster.lock`, [`Error::Declared`] when a selection fails to walk or a host's placements
    /// fail to compose, and [`Error::MissingId`],
    /// [`Error::MissingCopy`], [`Error::Sealed`] and [`Error::Coverage`] when the resolutions fail
    /// to cover the declaration.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let manifest = Manifest::open(dir)?;
        let mut lock = Lock::read(&manifest.dir)?.ok_or_else(|| Error::NoLock {
            path: manifest.dir.join(LOCK),
        })?;
        let secrets = manifest.dir.join(SECRETS);
        let hosts = manifest.hosts(
            |name| {
                lock.hosts
                    .remove(name)
                    .ok_or_else(|| Error::MissingId { host: name.clone() })
            },
            |host, source, associated_data| {
                Ok(SealedCopy {
                    sealed: read_copy(&copy_path(&secrets, host, source))?,
                    associated_data: associated_data.map(str::to_owned),
                })
            },
        )?;
        if let Some(host) = lock.hosts.keys().next() {
            return Err(Error::coverage(format!(
                "expected cluster.lock to resolve the hosts cluster.toml declares, found `{host}` \
                 beyond them"
            )));
        }
        let document = &manifest.document;
        Ok(Declaration {
            nixpkgs: pin(&lock.pins, &document.nixpkgs())?,
            belmont: pin(&lock.pins, &document.cluster.belmont)?,
            state_version: document.cluster.state_version.clone(),
            roles: document.roles.clone(),
            name: manifest.name,
            id: lock.cluster,
            operators: lock.operators,
            hosts,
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

    /// Returns the belmont pin: the belmont that locked the declaration, which evaluates it.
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
        self.roles
            .builder(host.platform, |name| self.hosts[name].platform)
            .map(|name| &self.hosts[name])
    }

    /// Returns the cluster's topology: each host's name and id, the hosts of each role, and the
    /// operator's endpoints.
    ///
    /// # Errors
    ///
    /// [`Error::Topology`] when a role names a host the declaration lacks, which
    /// [`Declaration::open`] refuses first.
    pub fn topology(&self) -> Result<Topology> {
        let hosts = self
            .hosts
            .iter()
            .map(|(name, host)| (name.clone(), host.id))
            .collect();
        let Roles {
            log,
            object,
            builder,
        } = self.roles.clone();
        let roles = protocol::Roles {
            log,
            object,
            builder: builder.0,
        };
        let operators = self.operators.iter().copied().collect();
        Ok(Topology::new(hosts, roles, operators)?)
    }

    /// Mints the credential `host` boots with, under `root`.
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
        let id = |name: &Name| self.hosts[name].id;
        let mut object: Vec<_> = self.roles.object.iter().map(id).collect();
        object.sort();
        let names = Names {
            cluster: self.name.clone(),
            host: host.name.clone(),
        };
        let bootstrap = Bootstrap {
            log: id(&self.roles.log),
            object,
            operators: self.operators.clone(),
        };
        Ok(Credential::new(root, names, bootstrap))
    }
}

impl Manifest {
    /// Resolves the declaration under `root` and writes its resolutions: every id, every pin, a
    /// sealed copy of every secret for each host that receives it. Returns the cluster as [`Declaration::open`] reads it
    /// back.
    ///
    /// `belmont` is the pin of the belmont that locks, a pin of [`Manifest::belmont`]. Every other
    /// flake reference the declaration names keeps the pin `cluster.lock` records for it, and one
    /// that `cluster.lock` lacks is resolved with `resolve`, which is [`Pin::resolve`] outside
    /// tests.
    ///
    /// Each intake is opened under the root with its source as associated data, and each copy is
    /// sealed under its host's seed at `clusters/<name>/secrets/<host>/<source>`: a placed file's
    /// with `[source, destination]`. The copies are a function of the root, the intakes and the
    /// declaration: sealing is deterministic, so an unchanged secret writes unchanged bytes. Every
    /// copy is sealed before anything is written, so a refusal leaves the cluster's files as they
    /// were.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `cluster.lock` records the cluster under another root,
    /// [`Error::Declared`] when `belmont` pins another reference, a selection fails to walk, a host
    /// fails to compose or an intake fails to open under `root` at its
    /// path, [`Error::Io`] when a file fails to read or write, and whatever `resolve`,
    /// [`Lock::read`] and [`Declaration::open`] refuse.
    pub async fn lock(
        self,
        root: &Seed<Root>,
        belmont: Pin,
        resolve: impl AsyncFn(&FlakeRef) -> Result<Pin>,
    ) -> Result<Declaration> {
        if &belmont.reference != self.belmont() {
            return Err(Error::declared(format!(
                "expected a pin of belmont `{}`, as cluster.toml names it, found one of `{}`",
                self.belmont(),
                belmont.reference
            )));
        }
        let cluster = root.child(&self.name);
        let locked = Lock::read(&self.dir)?;
        if let Some(locked) = &locked
            && locked.cluster != cluster.id()
        {
            return Err(Error::Root {
                locked: locked.cluster,
                derived: cluster.id(),
            });
        }
        let mut pins = Pins::from([(belmont.reference.to_string(), belmont)]);
        for reference in self.document.references() {
            let key = reference.to_string();
            if pins.contains_key(&key) {
                continue;
            }
            let pin = match locked.as_ref().and_then(|locked| locked.pins.get(&key)) {
                Some(pin) => pin.clone(),
                None => resolve(&reference).await?,
            };
            pins.insert(key, pin);
        }
        let seeds: BTreeMap<Name, Seed<identity::Host>> = self
            .document
            .nixos
            .hosts
            .keys()
            .map(|host| (host.clone(), cluster.child(host)))
            .collect();
        let copies = self.seal(root, &seeds)?;
        let lock = Lock {
            cluster: cluster.id(),
            operators: cluster.operator_keys().map(|key| key.public()).to_vec(),
            pins,
            hosts: seeds
                .iter()
                .map(|(host, seed)| (host.clone(), seed.id()))
                .collect(),
        };
        self.write(&copies, &lock)?;
        Declaration::open(&self.dir)
    }

    /// Returns every copy the hosts receive, with the path it is written to: each host resolves
    /// as [`Declaration::open`] resolves it, and each copy it receives is sealed under its seed in
    /// `seeds`.
    fn seal(
        &self,
        root: &Seed<Root>,
        seeds: &BTreeMap<Name, Seed<identity::Host>>,
    ) -> Result<Vec<(PathBuf, Sealed)>> {
        let secrets = self.dir.join(SECRETS);
        let mut plaintexts: BTreeMap<String, Zeroizing<Vec<u8>>> = BTreeMap::new();
        let mut sealed = Vec::new();
        self.hosts(
            |host| Ok(seeds[host].id()),
            |host, source, associated_data| {
                if !plaintexts.contains_key(source) {
                    let opened = source.parse::<Intake>()?.open(root, &self.directory)?;
                    plaintexts.insert(source.to_owned(), opened);
                }
                let copy =
                    seeds[host].seal(&associated_data.map(str::as_bytes), &plaintexts[source]);
                sealed.push((copy_path(&secrets, host, source), copy.clone()));
                Ok(SealedCopy {
                    sealed: copy,
                    associated_data: associated_data.map(str::to_owned),
                })
            },
        )?;
        Ok(sealed)
    }

    /// Replaces the cluster's sealed copies with `copies`, and writes `lock` as `cluster.lock`.
    fn write(&self, copies: &[(PathBuf, Sealed)], lock: &Lock) -> Result<()> {
        let secrets = self.dir.join(SECRETS);
        if secrets.exists() {
            fs_err::remove_dir_all(&secrets)?;
        }
        for (path, copy) in copies {
            if let Some(parent) = path.parent() {
                fs_err::create_dir_all(parent)?;
            }
            fs_err::write(path, copy.to_bytes())?;
        }
        fs_err::write(self.dir.join(LOCK), lock.to_string())?;
        Ok(())
    }

    /// Resolves every host the declaration holds: its id is the one `id` returns, and each copy it
    /// receives is the one `copy` returns for the host, the intake's source, and the associated
    /// data it is sealed with. Opening a declaration reads each copy, and authoring seals it.
    fn hosts(
        &self,
        mut id: impl FnMut(&Name) -> Result<Id<identity::Host>>,
        mut copy: impl FnMut(&Name, &str, [&str; 2]) -> Result<SealedCopy>,
    ) -> Result<BTreeMap<Name, Host>> {
        let selections = self.walk()?;
        self.document
            .nixos
            .hosts
            .keys()
            .map(|name| {
                let id = id(name)?;
                let mut copy =
                    |source: &str, associated_data: [&str; 2]| copy(name, source, associated_data);
                let host = self.host(&selections, name, id, &mut copy)?;
                Ok((name.clone(), host))
            })
            .collect()
    }

    /// Resolves the host `name`, with its id `id`, from the walked `selections`: its roles with
    /// their inputs, what its selections compose, and its users.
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
        let roles = document
            .held(name)
            .map(|role| (role, self.inputs(role, name)))
            .collect();
        let (mut modules, mut packages) = (Vec::new(), BTreeSet::new());
        for selected in declared.selected() {
            let selection = &selections[(selected.root, selected.name)];
            modules.extend(selection.modules.iter().cloned());
            packages.extend(selection.packages.iter().cloned());
        }
        Ok(Host {
            name: name.clone(),
            id,
            location: declared.location.clone(),
            platform: declared.architecture.platform(),
            roles,
            modules,
            packages,
            users: declared.users.clone(),
            files,
        })
    }

    /// Returns the inputs of `role` on `host`.
    fn inputs(&self, role: Role, host: &Name) -> Inputs {
        match role {
            Role::Log => Inputs::Log,
            Role::Object => Inputs::Object,
            Role::Builder => Inputs::Builder(Builder {
                emulated_systems: self.document.emulated_systems(host),
            }),
        }
    }
}

/// Returns the pin of `reference` in `pins`.
fn pin(pins: &Pins, reference: &FlakeRef) -> Result<Pin> {
    pins.get(&reference.to_string()).cloned().ok_or_else(|| {
        Error::coverage(format!(
            "expected cluster.lock to pin `{reference}`, as cluster.toml names it"
        ))
    })
}

/// Returns where `host`'s copy of `source` sits below `secrets`.
fn copy_path(secrets: &Path, host: &Name, source: &str) -> PathBuf {
    secrets.join(host.as_str()).join(source)
}

/// Reads the sealed copy at `path`.
fn read_copy(path: &Path) -> Result<Sealed> {
    let bytes = match fs_err::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Error::MissingCopy {
                path: path.to_owned(),
            });
        }
        Err(error) => return Err(error.into()),
    };
    Sealed::try_from(bytes.as_slice()).map_err(|source| Error::Sealed {
        path: path.to_owned(),
        source,
    })
}
