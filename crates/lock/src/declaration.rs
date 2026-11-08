//! [`Declaration`]: a cluster's declaration and its resolutions, read together, held to each other,
//! and resolved onto every host. Opening one checks coverage; [`Manifest::lock`] writes the
//! resolutions it opens.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use gix::ObjectId;
use identity::{Bootstrap, Credential, Id, Name, Names, Root, Sealed, Seed};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::host::Host;
use crate::intake::Intake;
use crate::manifest::{Document, Manifest};
use crate::placement::{self, Placement, SealedCopy};
use crate::remote::{Remote, Repositories};
use crate::resolution::{self, LOCK, Lock, Nixpkgs};
use crate::role::{Builder, Inputs, Role, Topology};
use crate::tree::Selections;

/// The directory below a cluster's directory that holds its sealed copies, one directory per host.
const SECRETS: &str = "secrets";

/// A cluster's declaration with its resolutions: `cluster.toml` and `cluster.lock`, read together
/// and resolved onto every host.
///
/// A `Declaration` exists only if the declaration parses, its tree walks, every host composes, and
/// the resolutions cover it: an id for the cluster and every host, the nixpkgs pin of the declared
/// branch, and a sealed copy for every sealed file each host receives and every read key each
/// builder host loads. Each [`Host`] holds what it composes.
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
    belmont: ObjectId,
    nixpkgs: Nixpkgs,
    state_version: String,
    repositories: Repositories<Remote>,
    hosts: BTreeMap<Name, Host>,
}

impl Declaration {
    /// Reads the cluster at `dir`, `<repository>/clusters/<name>`, holds its resolutions to its
    /// declaration, and resolves every host.
    ///
    /// # Errors
    ///
    /// Whatever [`Manifest::open`] and [`Lock::read`] refuse, [`Error::NoLock`] when the cluster has
    /// no `cluster.lock`, [`Error::Declared`] when a selection
    /// fails to walk or a host's placements fail to compose, and [`Error::MissingId`],
    /// [`Error::MissingCopy`], [`Error::Sealed`] and [`Error::Coverage`] when the resolutions fail
    /// to cover the declaration.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let manifest = Manifest::open(dir)?;
        let mut lock = Lock::read(&manifest.dir)?.ok_or_else(|| Error::NoLock {
            path: manifest.dir.join(LOCK),
        })?;
        if lock.nixpkgs.branch != manifest.nixpkgs() {
            return Err(Error::coverage(format!(
                "expected cluster.lock to pin nixpkgs `{}`, as cluster.toml declares, found `{}`",
                manifest.nixpkgs(),
                lock.nixpkgs.branch
            )));
        }
        let selections = manifest.walk()?;
        let hosts = manifest
            .document
            .nixos
            .hosts
            .keys()
            .map(|name| {
                let id = lock
                    .hosts
                    .remove(name)
                    .ok_or_else(|| Error::MissingId { host: name.clone() })?;
                let host = Host::resolve(&manifest, &selections, name, id)?;
                Ok((name.clone(), host))
            })
            .collect::<Result<_>>()?;
        if let Some(host) = lock.hosts.keys().next() {
            return Err(Error::coverage(format!(
                "expected cluster.lock to resolve the hosts cluster.toml declares, found `{host}` \
                 beyond them"
            )));
        }
        let Manifest { name, document, .. } = manifest;
        Ok(Declaration {
            name,
            id: lock.cluster,
            belmont: lock.belmont,
            nixpkgs: lock.nixpkgs,
            state_version: document.cluster.state_version,
            repositories: document.repositories,
            hosts,
        })
    }

    /// Returns the cluster's name.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the cluster's id: the operator's endpoint.
    #[must_use]
    pub fn id(&self) -> Id<identity::Cluster> {
        self.id
    }

    /// Returns the commit of the belmont that authored the lock, which every build evaluates.
    #[must_use]
    pub fn belmont(&self) -> ObjectId {
        self.belmont
    }

    /// Returns the nixpkgs pin.
    #[must_use]
    pub fn nixpkgs(&self) -> &Nixpkgs {
        &self.nixpkgs
    }

    /// Returns the NixOS release the hosts' state follows, their `system.stateVersion`.
    #[must_use]
    pub fn state_version(&self) -> &str {
        &self.state_version
    }

    /// Returns the repositories the cluster depends on.
    #[must_use]
    pub fn repositories(&self) -> &Repositories<Remote> {
        &self.repositories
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

    /// Returns which hosts hold each role, and the cluster's members.
    #[must_use]
    pub fn topology(&self) -> Topology {
        let mut topology = Topology::default();
        for host in self.hosts.values() {
            topology.members.insert(host.id);
            for role in host.roles.keys() {
                match role {
                    Role::Log => topology.log = Some(host.id),
                    Role::Object => {
                        topology.object.insert(host.id);
                    }
                    Role::Builder => topology.builder = Some(host.id),
                }
            }
        }
        topology
    }

    /// Mints the credential `host` boots with, under `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `root` is other than the root the cluster was locked under, and
    /// [`Error::Declared`] when the cluster declares no log.
    pub fn credential(&self, root: &Seed<Root>, host: &Host) -> Result<Credential> {
        resolution::check_root(self.id, root.child(&self.name).id())?;
        let Topology { log, object, .. } = self.topology();
        let log = log.ok_or_else(|| {
            Error::declared(format!(
                "expected a log host in cluster `{}`, found none; a credential bootstraps from it",
                self.name
            ))
        })?;
        let names = Names {
            cluster: self.name.clone(),
            host: host.name.clone(),
        };
        let bootstrap = Bootstrap {
            log,
            object: object.into_iter().collect(),
        };
        Ok(Credential::new(root, names, bootstrap))
    }
}

impl Host {
    /// Resolves the host `name` that `manifest` declares, with its id `id`: its roles, their
    /// inputs, the copies sealed for it, and what its selections compose.
    fn resolve(
        manifest: &Manifest,
        selections: &Selections,
        name: &Name,
        id: Id<identity::Host>,
    ) -> Result<Host> {
        let document = &manifest.document;
        let declared = &document.nixos.hosts[name];
        let placements = placement::placements(name, declared, selections)?;
        let secrets = manifest.dir.join(SECRETS);
        let copies = copies(document, name, &placements)
            .into_iter()
            .map(|(source, associated_data)| {
                let copy = SealedCopy {
                    sealed: read_copy(&copy_path(&secrets, name, source))?,
                    associated_data: associated_data.map(str::to_owned),
                };
                Ok((source, copy))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let roles = document
            .held(name)
            .map(|role| (role, inputs(role, document, &copies)))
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
            files: placements
                .iter()
                .map(|placement| placement.file(&copies))
                .collect(),
        })
    }
}

impl Manifest {
    /// Resolves the declaration under `root` and writes its resolutions: every id, a sealed copy
    /// of every sealed file for each host that receives it, the read keys for every builder host,
    /// and `cluster.lock` pinning `belmont` and `nixpkgs`. Returns the cluster as
    /// [`Declaration::open`] reads it back.
    ///
    /// Each intake is opened under the root with its source as associated data, and each copy is
    /// sealed under its host's seed with `[source, destination]`, at
    /// `clusters/<name>/secrets/<host>/<source>`. The copies are a function of the root, the
    /// intakes and the declaration: sealing is deterministic, so an unchanged secret writes
    /// unchanged bytes. Every copy is sealed before anything is written, so a refusal leaves the
    /// cluster's files as they were.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `cluster.lock` records the cluster under another root,
    /// [`Error::Declared`] when `nixpkgs` pins another branch, a selection fails to walk, a host
    /// fails to compose or an intake fails to open under `root` at its path, [`Error::Io`] when a
    /// file fails to read or write, and whatever [`Lock::read`] and [`Declaration::open`] refuse.
    pub fn lock(
        self,
        root: &Seed<Root>,
        belmont: ObjectId,
        nixpkgs: Nixpkgs,
    ) -> Result<Declaration> {
        if nixpkgs.branch != self.nixpkgs() {
            return Err(Error::declared(format!(
                "expected a pin of nixpkgs `{}`, found one of `{}`",
                self.nixpkgs(),
                nixpkgs.branch
            )));
        }
        let cluster = root.child(&self.name);
        if let Some(locked) = Lock::read(&self.dir)? {
            resolution::check_root(locked.cluster, cluster.id())?;
        }
        let seeds: BTreeMap<&Name, Seed<identity::Host>> = self
            .document
            .nixos
            .hosts
            .keys()
            .map(|host| (host, cluster.child(host)))
            .collect();
        let copies = self.seal(root, &seeds)?;
        let lock = Lock {
            belmont,
            nixpkgs,
            cluster: cluster.id(),
            hosts: seeds
                .iter()
                .map(|(host, seed)| ((*host).clone(), seed.id()))
                .collect(),
        };
        self.write(&copies, &lock)?;
        Declaration::open(&self.dir)
    }

    /// Returns every copy the hosts receive, sealed under each host's seed in `seeds`, with the
    /// path it is written to.
    fn seal(
        &self,
        root: &Seed<Root>,
        seeds: &BTreeMap<&Name, Seed<identity::Host>>,
    ) -> Result<Vec<(PathBuf, Sealed)>> {
        let selections = self.walk()?;
        let secrets = self.dir.join(SECRETS);
        let mut plaintexts: BTreeMap<String, Zeroizing<Vec<u8>>> = Repositories::read_keys(root)
            .iter()
            .map(|(name, key)| (name.to_owned(), key.to_bytes()))
            .collect();
        let mut sealed = Vec::new();
        for (host, seed) in seeds {
            let declared = &self.document.nixos.hosts[*host];
            let placements = placement::placements(host, declared, &selections)?;
            for (source, associated_data) in copies(&self.document, host, &placements) {
                if !plaintexts.contains_key(source) {
                    let opened = source.parse::<Intake>()?.open(root, &self.repository)?;
                    plaintexts.insert(source.to_owned(), opened);
                }
                let copy = seed.seal(&associated_data.map(str::as_bytes), &plaintexts[source]);
                sealed.push((copy_path(&secrets, host, source), copy));
            }
        }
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

    /// Walks every selection the manifest's hosts name, once.
    pub(crate) fn walk(&self) -> Result<Selections> {
        let mut selections = Selections::default();
        for (host, declared) in &self.document.nixos.hosts {
            selections
                .walk(&self.repository, declared.selected())
                .map_err(|error| Error::declared(format!("host `{host}`: {error}")))?;
        }
        Ok(selections)
    }
}

/// Returns the inputs of `role` on a host, a builder's read keys taken from `copies`.
fn inputs(role: Role, document: &Document, copies: &BTreeMap<&str, SealedCopy>) -> Inputs {
    match role {
        Role::Log => Inputs::Log,
        Role::Object => Inputs::Object,
        Role::Builder => Inputs::Builder(Box::new(Builder {
            platforms: document.platforms(),
            repositories: document.repositories.clone(),
            read_keys: document.repositories.map(|name, _| copies[name].clone()),
        })),
    }
}

/// Returns each copy sealed for `host`, by source, with the associated data it is sealed with:
/// each sealed source its placements name, and each repository's read key when it holds the
/// builder, whose associated data is the repository's name twice.
fn copies<'a>(
    document: &'a Document,
    host: &Name,
    placements: &'a [Placement<'a>],
) -> BTreeMap<&'a str, [&'a str; 2]> {
    let mut copies: BTreeMap<_, _> = placements
        .iter()
        .filter_map(|placement| Some((placement.source, placement.associated_data()?)))
        .collect();
    if document.held(host).any(|role| role == Role::Builder) {
        copies.extend(
            document
                .repositories
                .iter()
                .map(|(name, _)| (name, [name, name])),
        );
    }
    copies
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
