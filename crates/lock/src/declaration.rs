//! [`Declaration`]: a cluster's declaration and its resolutions, read together, held to each other,
//! and resolved onto every host. Opening one checks coverage; authoring one is a seed moment.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use gix::ObjectId;
use identity::{Bootstrap, Credential, EndpointId, Id, Name, Names, Root, Sealed, Seed};
use nix::System;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::host::{Composition, Host};
use crate::manifest::{Document, Manifest};
use crate::placement::{self, Placement, SealedCopy};
use crate::remote::{Remote, Repositories};
use crate::resolution::{LOCK, Lock, Nixpkgs, Resolved};
use crate::role::{Builder, Log, Object, Role, Roles, Topology};
use crate::tree::{self, Selections};

/// The directory below a cluster's directory that holds its sealed copies, one directory per host.
const SECRETS: &str = "secrets";

/// A cluster's declaration with its resolutions: `cluster.toml` and `cluster.lock`, read together
/// and resolved onto every host.
///
/// A `Declaration` exists only if the declaration parses, its tree walks, every host composes, and
/// the resolutions cover it: an id for the cluster, every host and every service, the nixpkgs pin
/// of the declared branch, and a sealed copy for every sealed file each host receives and every
/// read key each builder host loads. Each [`Host`] holds what it composes.
///
/// # Examples
///
/// ```no_run
/// use lock::Declaration;
///
/// let declaration = Declaration::open("infra/clusters/dev")?;
/// for (name, host) in declaration.hosts() {
///     println!("{name} ({}): {} files", host.system(), host.composition().files.len());
/// }
/// # Ok::<(), lock::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    name: Name,
    belmont: ObjectId,
    nixpkgs: Nixpkgs,
    id: Id<identity::Cluster>,
    repositories: Repositories<Remote>,
    hosts: BTreeMap<Name, Host>,
}

impl Declaration {
    /// Reads the cluster at `dir`, `<repository>/clusters/<name>`, holds its resolutions to its
    /// declaration, and resolves every host.
    ///
    /// # Errors
    ///
    /// Whatever [`Manifest::open`] and [`Lock::open`] refuse, [`Error::Declared`] when a selection
    /// fails to walk or a host's placements fail to compose, and [`Error::Coverage`] when the
    /// resolutions fail to cover the declaration.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let manifest = Manifest::open(dir)?;
        let mut lock = Lock::open(&manifest.dir)?;
        if lock.nixpkgs.branch != manifest.nixpkgs() {
            return Err(Error::coverage(format!(
                "cluster.lock pins nixpkgs `{}` and cluster.toml declares `{}`",
                lock.nixpkgs.branch,
                manifest.nixpkgs()
            )));
        }
        let selections = walk(&manifest)?;
        let secrets = manifest.dir.join(SECRETS);
        let Manifest { name, document, .. } = manifest;
        let systems: BTreeSet<System> = document
            .nixos
            .hosts
            .values()
            .map(|declared| declared.architecture.system())
            .collect();
        let mut hosts = BTreeMap::new();
        for (host, declared) in &document.nixos.hosts {
            let resolved = lock.hosts.remove(host).ok_or_else(|| {
                Error::coverage(format!("cluster.lock resolves no id for host `{host}`"))
            })?;
            let services = services(&document, host, resolved.services)?;
            let placements = placement::placements(host, declared, &selections)?;
            let copies = copies(&document, host, &placements)
                .into_iter()
                .map(|(source, data)| {
                    let sealed = read_copy(&secrets, host, source)?;
                    let associated_data = data.map(str::to_owned);
                    Ok((
                        source,
                        SealedCopy {
                            sealed,
                            associated_data,
                        },
                    ))
                })
                .collect::<Result<BTreeMap<_, _>>>()?;
            let mut composition = Composition {
                users: declared.users.iter().map(ToString::to_string).collect(),
                files: placements
                    .iter()
                    .map(|placement| placement.file(&copies))
                    .collect(),
                roles: roles(&document, &services, &systems, &copies),
                ..Composition::default()
            };
            for selected in declared.selected() {
                let selection = &selections[&(selected.root, selected.name.clone())];
                composition
                    .modules
                    .extend(selection.modules.iter().cloned());
                composition
                    .packages
                    .extend(selection.packages.iter().cloned());
            }
            hosts.insert(
                host.clone(),
                Host {
                    declared: declared.clone(),
                    id: resolved.id,
                    services,
                    composition,
                },
            );
        }
        if let Some(host) = lock.hosts.keys().next() {
            return Err(Error::coverage(format!(
                "cluster.lock resolves host `{host}`, which cluster.toml does not declare"
            )));
        }
        Ok(Declaration {
            name,
            belmont: lock.belmont,
            nixpkgs: lock.nixpkgs,
            id: lock.cluster,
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

    /// Returns the revision of the belmont that authored the lock, which every build evaluates.
    #[must_use]
    pub fn belmont(&self) -> ObjectId {
        self.belmont
    }

    /// Returns the nixpkgs pin.
    #[must_use]
    pub fn nixpkgs(&self) -> &Nixpkgs {
        &self.nixpkgs
    }

    /// Returns the repositories the cluster depends on.
    #[must_use]
    pub fn repositories(&self) -> &Repositories<Remote> {
        &self.repositories
    }

    /// Returns every host, by name.
    pub fn hosts(&self) -> impl Iterator<Item = (&Name, &Host)> {
        self.hosts.iter()
    }

    /// Returns the host `name`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when the cluster declares no such host.
    pub fn host(&self, name: &Name) -> Result<&Host> {
        self.hosts.get(name).ok_or_else(|| {
            Error::declared(format!("cluster `{}` declares no host `{name}`", self.name))
        })
    }

    /// Returns where the cluster's services are, and its members.
    #[must_use]
    pub fn topology(&self) -> Topology {
        let holding = |role| -> Vec<Id<identity::Service>> {
            self.hosts
                .values()
                .filter_map(|host| host.services.get(&role).copied())
                .collect()
        };
        let members: BTreeSet<EndpointId> = self
            .hosts
            .values()
            .flat_map(|host| {
                std::iter::once(host.id.endpoint_id())
                    .chain(host.services.values().map(|id| id.endpoint_id()))
            })
            .collect();
        Topology {
            log: holding(Role::Log),
            object: holding(Role::Object),
            builder: holding(Role::Builder),
            members: members.into_iter().collect(),
        }
    }

    /// Mints the credential `host` boots with, under `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when the cluster declares no such host or no log, and [`Error::Root`]
    /// when `root` is not the root the cluster was locked under.
    pub fn credential(&self, root: &Seed<Root>, host: &Name) -> Result<Credential> {
        self.host(host)?;
        let derived = root.child(&self.name).id();
        if derived != self.id {
            return Err(Error::Root {
                locked: self.id,
                derived,
            });
        }
        let topology = self.topology();
        let log = topology.log.first().copied().ok_or_else(|| {
            Error::declared(format!(
                "expected a log host in cluster `{}`, found none; a credential bootstraps from it",
                self.name
            ))
        })?;
        let names = Names {
            cluster: self.name.clone(),
            host: host.clone(),
        };
        Ok(Credential::new(
            root,
            names,
            Bootstrap {
                log,
                object: topology.object,
            },
        ))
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
    /// file fails to read or write, and whatever [`Lock::open`] and [`Declaration::open`] refuse.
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
        let derived = cluster.id();
        match Lock::open(&self.dir) {
            Ok(locked) if locked.cluster != derived => {
                return Err(Error::Root {
                    locked: locked.cluster,
                    derived,
                });
            }
            Ok(_) => {}
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let selections = walk(&self)?;
        let hosts = &self.document.nixos.hosts;

        let secrets = self.dir.join(SECRETS);
        let mut plaintexts: BTreeMap<String, Zeroizing<Vec<u8>>> = Repositories::read_keys(root)
            .iter()
            .map(|(name, key)| (name.to_owned(), key.to_bytes()))
            .collect();
        let mut sealed = Vec::new();
        for (host, declared) in hosts {
            let seed = cluster.child(host);
            let placements = placement::placements(host, declared, &selections)?;
            for (source, data) in copies(&self.document, host, &placements) {
                if !plaintexts.contains_key(source) {
                    let opened = open_intake(root, &self.repository, source)?;
                    plaintexts.insert(source.to_owned(), opened);
                }
                let copy = seed.seal(&data.map(str::as_bytes), &plaintexts[source]);
                sealed.push((copy_path(&secrets, host, source), copy));
            }
        }
        let lock = Lock {
            belmont,
            nixpkgs,
            cluster: derived,
            hosts: hosts
                .keys()
                .map(|host| {
                    let seed = cluster.child(host);
                    let services = self
                        .document
                        .roles
                        .held(host)
                        .map(|role| (role, seed.child(&role.name()).id()))
                        .collect();
                    let id = seed.id();
                    (host.clone(), Resolved { id, services })
                })
                .collect(),
        };

        if secrets.exists() {
            fs_err::remove_dir_all(&secrets)?;
        }
        for (path, copy) in sealed {
            if let Some(parent) = path.parent() {
                fs_err::create_dir_all(parent)?;
            }
            fs_err::write(path, copy.to_bytes())?;
        }
        fs_err::write(self.dir.join(LOCK), lock.to_string())?;
        Declaration::open(&self.dir)
    }
}

/// Holds the services `cluster.lock` resolves on `host` to the roles `cluster.toml` places there:
/// one id for each, and none beyond them.
fn services(
    document: &Document,
    host: &Name,
    mut resolved: BTreeMap<Role, Id<identity::Service>>,
) -> Result<BTreeMap<Role, Id<identity::Service>>> {
    let held = document
        .roles
        .held(host)
        .map(|role| {
            resolved.remove(&role).map(|id| (role, id)).ok_or_else(|| {
                Error::coverage(format!(
                    "cluster.lock resolves no id for the {role} service on `{host}`"
                ))
            })
        })
        .collect::<Result<_>>()?;
    if let Some(role) = resolved.keys().next() {
        return Err(Error::coverage(format!(
            "cluster.lock resolves a {role} service on `{host}`, which cluster.toml does not place \
             there"
        )));
    }
    Ok(held)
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
    if document.roles.held(host).any(|role| role == Role::Builder) {
        copies.extend(
            document
                .repositories
                .iter()
                .map(|(name, _)| (name, [name, name])),
        );
    }
    copies
}

/// Returns the roles a host holds by `services`, each with the settings `cluster.toml` declares,
/// and a builder's read keys from `copies`.
fn roles(
    document: &Document,
    services: &BTreeMap<Role, Id<identity::Service>>,
    systems: &BTreeSet<System>,
    copies: &BTreeMap<&str, SealedCopy>,
) -> Roles {
    let held = |role| services.contains_key(&role);
    Roles {
        log: document
            .roles
            .log
            .as_ref()
            .filter(|_| held(Role::Log))
            .map(|_| Log {}),
        object: document
            .roles
            .object
            .as_ref()
            .filter(|_| held(Role::Object))
            .map(|object| Object {
                grace_days: object.grace_days,
            }),
        builder: document
            .roles
            .builder
            .as_ref()
            .filter(|_| held(Role::Builder))
            .map(|builder| Builder {
                jobs: builder.jobs,
                cores: builder.cores,
                systems: systems.clone(),
                repositories: document.repositories.clone(),
                read_keys: document.repositories.map(|name, _| copies[name].clone()),
            }),
    }
}

/// Returns where `host`'s copy of `source` sits below `secrets`.
fn copy_path(secrets: &Path, host: &Name, source: &str) -> PathBuf {
    secrets.join(host.as_str()).join(source)
}

/// Reads `host`'s sealed copy of `source` below `secrets`.
fn read_copy(secrets: &Path, host: &Name, source: &str) -> Result<Sealed> {
    let path = copy_path(secrets, host, source);
    let bytes = fs_err::read(&path).map_err(|_| {
        Error::coverage(format!(
            "expected a sealed copy of `{source}` for `{host}` at {}, found none",
            path.display()
        ))
    })?;
    Sealed::try_from(bytes.as_slice()).map_err(|source| {
        Error::coverage(format!(
            "expected a sealed copy at {}, found bytes that do not decode: {source}",
            path.display()
        ))
    })
}

/// Opens the intake at `source` under `root`, with the source as associated data.
fn open_intake(root: &Seed<Root>, repository: &Path, source: &str) -> Result<Zeroizing<Vec<u8>>> {
    let bytes = fs_err::read(repository.join(source))?;
    let sealed = Sealed::try_from(bytes.as_slice())?;
    root.open(&[source.as_bytes()], &sealed).map_err(|_| {
        Error::declared(format!(
            "expected `{source}` sealed under this root for this path, found bytes that do not \
             open; seal it again with `belmont secret`"
        ))
    })
}

/// Walks every selection the manifest's hosts name, once.
fn walk(manifest: &Manifest) -> Result<Selections> {
    let mut selections = Selections::new();
    for (host, declared) in &manifest.document.nixos.hosts {
        for selected in declared.selected() {
            let key = (selected.root, selected.name.clone());
            if selections.contains_key(&key) {
                continue;
            }
            let selection = tree::selection(&manifest.repository, selected.root, selected.name)
                .map_err(|error| Error::declared(format!("host `{host}`: {error}")))?;
            selections.insert(key, selection);
        }
    }
    Ok(selections)
}
