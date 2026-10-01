//! [`Declaration`]: a cluster's declaration and its resolutions, read together and held to each
//! other. Opening one checks coverage; authoring one is a seed moment.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use gix::ObjectId;
use identity::{Bootstrap, Credential, EndpointId, Id, Name, Names, Root, Sealed, Seed};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::host::{Host, ROOT, UserName};
use crate::input::{self, Builder, Directory, Fetch, File, Input, Object, Spec, Topology};
use crate::manifest::{CLUSTERS, Manifest, Roles};
use crate::remote::{Remote, Repositories};
use crate::resolution::{LOCK, Lock, Nixpkgs, Resolved};
use crate::role::Role;
use crate::tree::{self, Destination, RootName, Selection};

/// The directory below a cluster's directory that holds its sealed copies, one directory per host.
const SECRETS: &str = "secrets";

/// The mode an ancestor directory below a user's home is created with.
const OWNED: &str = "0700";

/// The mode an ancestor directory on the way to an absolute path is created with.
const SYSTEM: &str = "0755";

/// The mode a sealed file's plaintext lands at.
const SEALED: &str = "0600";

/// The group a user's files belong to.
const USERS: &str = "users";

/// Every selection a cluster's hosts name, walked once.
type Selections = BTreeMap<(tree::Root, RootName), Selection>;

/// A cluster's declaration with its resolutions: `cluster.toml` and `cluster.lock`, read together.
///
/// A `Declaration` exists only if the declaration parses, its tree walks, every host composes, and
/// the resolutions cover it: an id for the cluster, every host and every service, the nixpkgs pin
/// of the declared branch, and a sealed copy for every sealed file each host receives and every
/// read key each builder host loads. Everything else (selections, placed files, modes, topology)
/// is derived from it.
///
/// # Examples
///
/// ```no_run
/// use lock::Declaration;
///
/// let declaration = Declaration::open("infra/clusters/dev")?;
/// for (name, host) in declaration.hosts() {
///     let input = serde_json::to_string(&declaration.input(name)?)?;
///     println!("{name} ({}): {} bytes of input", host.system(), input.len());
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    name: Name,
    belmont: ObjectId,
    nixpkgs: Nixpkgs,
    id: Id<identity::Cluster>,
    repositories: Repositories<Remote>,
    roles: Roles,
    hosts: BTreeMap<Name, Host>,
    selections: Selections,
}

/// A sealed copy a host receives: its source and the destination its associated data names. A
/// read key's source is the repository name it derives under, and every other source is an intake.
#[derive(Debug)]
struct SealedCopy<'a> {
    source: &'a str,
    destination: String,
}

impl Declaration {
    /// Reads the cluster at `dir`, `<repository>/clusters/<name>`, and holds its resolutions to
    /// its declaration.
    ///
    /// # Errors
    ///
    /// Whatever [`Manifest::open`] and [`Lock::open`] refuse, [`Error::Declared`] when a selection
    /// fails to walk or a host's placements fail to compose, and [`Error::Coverage`] when the
    /// resolutions fail to cover the declaration.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let manifest = Manifest::open(dir)?;
        let lock = Lock::open(&manifest.dir)?;
        let selections = walk(&manifest)?;
        let declaration = Declaration::join(manifest.clone(), lock, selections)?;
        declaration.cover(&manifest.dir)?;
        Ok(declaration)
    }

    /// Joins a declaration with its resolutions: every declared host and service takes its id, and
    /// the resolutions hold exactly those ids.
    fn join(manifest: Manifest, mut lock: Lock, selections: Selections) -> Result<Self> {
        let Manifest { name, document, .. } = manifest;
        if lock.nixpkgs.branch != document.cluster.nixpkgs {
            return Err(Error::coverage(format!(
                "cluster.lock pins nixpkgs `{}` and cluster.toml declares `{}`",
                lock.nixpkgs.branch, document.cluster.nixpkgs
            )));
        }
        let mut hosts = BTreeMap::new();
        for (host, declared) in document.nixos.hosts {
            let Resolved { id, mut services } = lock.hosts.remove(&host).ok_or_else(|| {
                Error::coverage(format!("cluster.lock resolves no id for host `{host}`"))
            })?;
            let held: BTreeMap<Role, _> = document
                .roles
                .held(&host)
                .map(|role| {
                    services.remove(&role).map(|id| (role, id)).ok_or_else(|| {
                        Error::coverage(format!(
                            "cluster.lock resolves no id for the {role} service on `{host}`"
                        ))
                    })
                })
                .collect::<Result<_>>()?;
            if let Some(role) = services.keys().next() {
                return Err(Error::coverage(format!(
                    "cluster.lock resolves a {role} service on `{host}`, which cluster.toml does \
                     not place there"
                )));
            }
            hosts.insert(
                host,
                Host {
                    declared,
                    id,
                    services: held,
                },
            );
        }
        if let Some(host) = lock.hosts.keys().next() {
            return Err(Error::coverage(format!(
                "cluster.lock resolves host `{host}`, which cluster.toml does not declare"
            )));
        }
        let declaration = Declaration {
            name,
            belmont: lock.belmont,
            nixpkgs: lock.nixpkgs,
            id: lock.cluster,
            repositories: document.repositories,
            roles: document.roles,
            hosts,
            selections,
        };
        for host in declaration.hosts.keys() {
            declaration.files(host)?;
        }
        Ok(declaration)
    }

    /// Checks every sealed copy each host receives is under `dir` and reads as sealed bytes.
    fn cover(&self, dir: &Path) -> Result<()> {
        for host in self.hosts.keys() {
            for copy in self.copies(host)? {
                let path = dir.join(SECRETS).join(host.as_str()).join(copy.source);
                let bytes = fs_err::read(&path).map_err(|_| {
                    Error::coverage(format!(
                        "expected a sealed copy of `{}` for `{host}` at {}, found none",
                        copy.source,
                        path.display()
                    ))
                })?;
                Sealed::try_from(bytes.as_slice()).map_err(|source| {
                    Error::coverage(format!(
                        "expected a sealed copy at {}, found bytes that do not decode: {source}",
                        path.display()
                    ))
                })?;
            }
        }
        Ok(())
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

    /// Returns what `host` builds from: its composition and the cluster's topology.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when the cluster declares no such host.
    pub fn input(&self, host: &Name) -> Result<Input<'_>> {
        let (host, declared) = self.host(host)?;
        let mut modules = Vec::new();
        let mut packages = BTreeSet::new();
        for selected in declared.declared.selected() {
            let selection = self.selection(selected.root, selected.name);
            modules.extend(selection.modules.iter().map(String::as_str));
            packages.extend(selection.packages.iter().map(String::as_str));
        }
        let holds = |role| declared.services.contains_key(&role);
        let roles = input::Roles {
            log: holds(Role::Log),
            object: self
                .roles
                .object
                .as_ref()
                .filter(|_| holds(Role::Object))
                .map(|object| Object {
                    grace_days: object.grace_days,
                }),
            builder: self
                .roles
                .builder
                .as_ref()
                .filter(|_| holds(Role::Builder))
                .map(|builder| Builder {
                    jobs: builder.jobs,
                    cores: builder.cores,
                    repositories: &self.repositories,
                    systems: self.hosts.values().map(Host::system).collect(),
                    credentials: self.credentials(host),
                }),
        };
        Ok(Input {
            spec: Spec {
                host,
                system: declared.system(),
                location: declared.location(),
                nixpkgs: Fetch::from(&self.nixpkgs),
                modules,
                packages,
                files: self.files(host)?,
                persist: declared.declared.users.iter().map(home).collect(),
                roles,
            },
            topology: self.topology(),
        })
    }

    /// Mints the credential `host` boots with, under `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when the cluster declares no such host or no log, and [`Error::Root`]
    /// when `root` is not the root the cluster was locked under.
    pub fn credential(&self, root: &Seed<Root>, host: &Name) -> Result<Credential> {
        let (host, _) = self.host(host)?;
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

    /// Returns the declared host `name`, or the refusal that names it.
    fn host<'a>(&'a self, name: &Name) -> Result<(&'a Name, &'a Host)> {
        self.hosts.get_key_value(name).ok_or_else(|| {
            Error::declared(format!("cluster `{}` declares no host `{name}`", self.name))
        })
    }

    /// Returns one walked selection.
    fn selection(&self, root: tree::Root, name: &RootName) -> &Selection {
        self.selections
            .get(&(root, name.clone()))
            .expect("the walk covers every selection a host names")
    }

    /// Returns the files `host` places: a `~` expanded for every user that carries it, ownership
    /// and ancestors from tree position, and one source per destination.
    fn files<'a>(&'a self, host: &Name) -> Result<Vec<File<'a>>> {
        let (host, declared) = self.host(host)?;
        let mut files = Vec::new();
        for selected in declared.declared.selected() {
            let carried = !selected.carriers.is_empty();
            for placed in &self.selection(selected.root, selected.name).files {
                if !tree::places(selected.root, placed.destination.tree(), carried) {
                    continue;
                }
                let sealed = placed.sealed.then(|| input::Sealed {
                    copy: self.copy_path(host, &placed.source),
                    destination: placed.destination.to_string(),
                    mode: SEALED,
                });
                files.extend(place(
                    placed.source.as_str(),
                    &placed.destination,
                    selected.carriers,
                    sealed,
                ));
            }
        }
        let mut taken = BTreeMap::new();
        for file in &files {
            if let Some(other) = taken.insert(file.path.as_str(), file.src) {
                return Err(Error::declared(format!(
                    "host `{host}`: expected one source for `{}`, found `{other}` and `{}`",
                    file.path, file.src
                )));
            }
        }
        Ok(files)
    }

    /// Returns the sealed copies `host` receives: one per sealed source its selections place on
    /// it, and one per read key when it holds the builder.
    fn copies(&self, host: &Name) -> Result<Vec<SealedCopy<'_>>> {
        let (_, declared) = self.host(host)?;
        let mut copies = Vec::new();
        let mut seen = BTreeSet::new();
        for selected in declared.declared.selected() {
            let carried = !selected.carriers.is_empty();
            for placed in &self.selection(selected.root, selected.name).files {
                let lands = tree::places(selected.root, placed.destination.tree(), carried);
                if placed.sealed && lands && seen.insert(placed.source.as_str()) {
                    copies.push(SealedCopy {
                        source: &placed.source,
                        destination: placed.destination.to_string(),
                    });
                }
            }
        }
        if declared.services.contains_key(&Role::Builder) {
            for (name, _) in self.repositories.iter() {
                copies.push(SealedCopy {
                    source: name,
                    destination: name.to_owned(),
                });
            }
        }
        Ok(copies)
    }

    /// Returns the read-key credentials of the builder on `host`.
    fn credentials(&self, host: &Name) -> Repositories<input::Credential> {
        self.repositories.map(|name, _| input::Credential {
            src: name,
            destination: name,
            copy: self.copy_path(host, name),
        })
    }

    /// Returns the repository-relative path of `host`'s sealed copy of `source`.
    fn copy_path(&self, host: &Name, source: &str) -> String {
        format!("{CLUSTERS}/{}/{SECRETS}/{host}/{source}", self.name)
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
        let hosts = self
            .document
            .nixos
            .hosts
            .keys()
            .map(|host| {
                let seed = cluster.child(host);
                let services = self
                    .document
                    .roles
                    .held(host)
                    .map(|role| (role, seed.child(&role.name()).id()))
                    .collect();
                (
                    host.clone(),
                    Resolved {
                        id: seed.id(),
                        services,
                    },
                )
            })
            .collect();
        let lock = Lock {
            belmont,
            nixpkgs,
            cluster: derived,
            hosts,
        };
        let declaration = Declaration::join(self.clone(), lock.clone(), selections)?;

        let secrets = self.dir.join(SECRETS);
        let mut plaintexts: BTreeMap<&str, Zeroizing<Vec<u8>>> = Repositories::read_keys(root)
            .iter()
            .map(|(name, key)| (name, key.to_bytes()))
            .collect();
        let mut copies = Vec::new();
        for host in declaration.hosts.keys() {
            let seed = cluster.child(host);
            for copy in declaration.copies(host)? {
                if !plaintexts.contains_key(copy.source) {
                    let opened = open_intake(root, &self.repository, copy.source)?;
                    plaintexts.insert(copy.source, opened);
                }
                let sealed = seed.seal(
                    &[copy.source.as_bytes(), copy.destination.as_bytes()],
                    &plaintexts[copy.source],
                );
                copies.push((secrets.join(host.as_str()).join(copy.source), sealed));
            }
        }

        if secrets.exists() {
            fs_err::remove_dir_all(&secrets)?;
        }
        for (path, sealed) in copies {
            if let Some(parent) = path.parent() {
                fs_err::create_dir_all(parent)?;
            }
            fs_err::write(path, sealed.to_bytes())?;
        }
        fs_err::write(self.dir.join(LOCK), lock.to_string())?;
        Declaration::open(&self.dir)
    }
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

/// Returns a user's home.
fn home(user: &UserName) -> String {
    format!("/home/{user}")
}

/// Resolves one placement onto the host: a home destination for each carrier, an absolute one
/// once. A home file belongs to its user and a root file to root.
fn place<'a>(
    source: &'a str,
    destination: &Destination,
    carriers: &'a [UserName],
    sealed: Option<input::Sealed>,
) -> Vec<File<'a>> {
    match destination {
        Destination::Home(below) => carriers
            .iter()
            .map(|user| {
                let base = home(user);
                File {
                    src: source,
                    path: format!("{base}/{below}"),
                    owner: user.as_str(),
                    group: USERS,
                    dirs: ancestors(below)
                        .map(|dir| Directory {
                            path: format!("{base}/{dir}"),
                            mode: OWNED,
                        })
                        .collect(),
                    sealed: sealed.clone(),
                }
            })
            .collect(),
        Destination::Absolute(below) => vec![File {
            src: source,
            path: format!("/{below}"),
            owner: ROOT,
            group: ROOT,
            dirs: ancestors(below)
                .skip(1)
                .map(|dir| Directory {
                    path: format!("/{dir}"),
                    mode: SYSTEM,
                })
                .collect(),
            sealed,
        }],
    }
}

/// Returns the proper ancestors of a relative path, shallowest first.
fn ancestors(relative: &str) -> impl Iterator<Item = &str> {
    relative.match_indices('/').map(|(at, _)| &relative[..at])
}
