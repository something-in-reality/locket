//! [`Declaration`]: a cluster's declaration and its pinned identity, read together, held to each
//! other, and resolved onto every host under the root seed. [`Declaration::open`] writes
//! `cluster.lock` when it changed, and opens the declaration; [`Declaration::record`] records the
//! state version of each host new to `cluster.lock`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use identity::{Credential, Id, Name, Names, RelayUrl, Root, Seed};
use nix::{FileSystemObject, FlakeRef};
use protocol::process::{File, RekeyedSecret};
use protocol::{Topic, Topology};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::file::{self, Rekey};
use crate::host::{Class, Declared, Host};
use crate::lock::{LOCK, Lock, Pinned, StateVersion};
use crate::membership::Membership;
use crate::manifest::Manifest;
use crate::secret::Secret;
use crate::tree::Imports;

/// A cluster's declaration with its pinned identity: `cluster.toml` and `cluster.lock`, read
/// together and resolved onto every host, with the infrastructure directory it sits in.
///
/// A `Declaration` exists only if the declaration parses, its tree walks, every host composes, and
/// `cluster.lock` holds to it: an id for the cluster and the log's host. Each [`Host`], of either
/// class, holds what it composes and each secret it reads as a secret rekeyed under the host's
/// seed. The topology names every NixOS host by its id; a darwin host is in no topology.
/// [`Declaration::open`] returns one.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
/// use declaration::Declaration;
///
/// let root = Seed::<Root>::read("root.seed")?;
/// let declaration = Declaration::open("infrastructure/clusters/dev", &root)?;
/// for host in declaration.hosts() {
///     println!("{} ({}): {} files", host.name(), host.platform(), host.files().len());
/// }
/// # Ok::<(), declaration::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    name: Name,
    cluster: Pinned,
    nixpkgs: FlakeRef,
    nix_darwin: Option<FlakeRef>,
    belmont: FlakeRef,
    state_versions: BTreeMap<Name, StateVersion>,
    topology: Topology,
    hosts: BTreeMap<Name, Host>,
    directory: FileSystemObject,
}

impl Declaration {
    /// Reads the declaration of the cluster at `dir`, which is `<infrastructure>/clusters/<name>`,
    /// with the infrastructure directory it sits in, resolves it under `root`, writes
    /// `cluster.lock` when it changed, and returns the cluster with every host resolved.
    ///
    /// Every id derives from `root`. The log's host and the relay are the ones the first lock pins.
    /// `cluster.lock` keeps the state version of each host the declaration declares and drops the
    /// others', so a host removed and declared again is new to it. Each secret a host reads is
    /// opened under `root` and sealed under the host's seed as the host resolves; sealing is
    /// deterministic, so an unchanged secret seals to unchanged bytes.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Ignore`] when a file fails to read or write, [`Error::Toml`]
    /// when `cluster.toml` or `cluster.lock` breaks its grammar, [`Error::Version`] when
    /// `cluster.lock` is of another version, [`Error::Declared`] when the directory is no
    /// cluster's, the declaration's relations fail to hold, an import fails to walk, a host fails
    /// to compose or a secret fails to open under `root`, [`Error::Root`] when `cluster.lock`
    /// records the cluster under another root, and [`Error::LogMoved`] and [`Error::RelayMoved`]
    /// when `[roles] log` or `[cluster] relay` names another than `cluster.lock` pins.
    pub fn open(dir: impl AsRef<Path>, root: &Seed<Root>) -> Result<Declaration> {
        Manifest::open(dir)?.lock(root)
    }

    /// Returns the cluster `manifest` declares with its pinned identity `lock`, under `root`, from
    /// the walked `imports`: resolves every host, and seals each secret a host reads under the
    /// host's seed.
    fn new(manifest: Manifest, lock: Lock, root: &Seed<Root>, imports: &Imports) -> Result<Self> {
        let cluster = root.child(&manifest.name);
        let mut plaintexts: BTreeMap<String, Zeroizing<Vec<u8>>> = BTreeMap::new();
        let hosts = manifest.hosts(imports, |host, source, associated_data| {
            if !plaintexts.contains_key(source) {
                let opened = source.parse::<Secret>()?.open(root, &manifest.directory)?;
                plaintexts.insert(source.to_owned(), opened);
            }
            let seed = cluster.child(host);
            Ok(RekeyedSecret {
                sealed: seed.seal(&associated_data.map(str::as_bytes), &plaintexts[source]),
                associated_data: associated_data.map(str::to_owned),
            })
        })?;
        let document = &manifest.document;
        let ids = document
            .nixos()
            .map(|name| (name.clone(), cluster.child(name).id()))
            .collect();
        // The declaration states no topic beyond the hosts' own records, and so no host writes one.
        let topics = BTreeMap::<Topic, BTreeSet<Name>>::new();
        let cluster = &document.cluster;
        Ok(Declaration {
            nixpkgs: cluster.nixpkgs.clone(),
            nix_darwin: cluster.nix_darwin.clone(),
            belmont: cluster.belmont.clone(),
            state_versions: lock.hosts,
            topology: Topology::new(ids, document.roles.clone(), topics)?,
            name: manifest.name,
            cluster: lock.cluster,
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
        self.cluster.id
    }

    /// Returns the membership each of the cluster's hosts holds: the cluster's name and pinned
    /// identity.
    #[must_use]
    pub fn membership(&self) -> Membership {
        Membership::new(self.name.clone(), self.cluster.clone())
    }

    /// Returns `[cluster] nixpkgs`: the flake reference of the nixpkgs the hosts build from.
    #[must_use]
    pub fn nixpkgs(&self) -> &FlakeRef {
        &self.nixpkgs
    }

    /// Returns `[cluster] nix-darwin`: the flake reference of the nix-darwin the darwin hosts
    /// compose with, which a cluster with a darwin host states.
    #[must_use]
    pub fn nix_darwin(&self) -> Option<&FlakeRef> {
        self.nix_darwin.as_ref()
    }

    /// Returns `[cluster] belmont`: where belmont's commits are fetched from, without a revision.
    #[must_use]
    pub fn belmont(&self) -> &FlakeRef {
        &self.belmont
    }

    /// Returns the state version `cluster.lock` records for `host`, or `None` for a host new to
    /// it, which [`Declaration::record`] records.
    #[must_use]
    pub fn state_version(&self, host: &Host) -> Option<&StateVersion> {
        self.state_versions.get(&host.name)
    }

    /// Records in `cluster.lock`, in the cluster's directory `dir`, the state version `newest`
    /// returns for the class of each host new to it, and returns every host's state version by
    /// its name. A host's state version is recorded once: the release its class's module system
    /// stated when the host first appeared, which its system keeps.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when `cluster.lock` fails to write.
    pub fn record(
        &self,
        dir: impl AsRef<Path>,
        mut newest: impl FnMut(Class) -> StateVersion,
    ) -> Result<BTreeMap<Name, StateVersion>> {
        let hosts: BTreeMap<Name, StateVersion> = self
            .hosts
            .values()
            .map(|host| {
                let version = self
                    .state_version(host)
                    .cloned()
                    .unwrap_or_else(|| newest(host.class()));
                (host.name.clone(), version)
            })
            .collect();
        if hosts != self.state_versions {
            let lock = Lock {
                cluster: self.cluster.clone(),
                hosts,
            };
            fs_err::write(dir.as_ref().join(LOCK), lock.to_string())?;
            return Ok(lock.hosts);
        }
        Ok(hosts)
    }

    /// Returns the relay the cluster's endpoints use, as `cluster.lock` pins it, or `None` for
    /// n0's relays and lookup.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.cluster.relay()
    }

    /// Returns every host, of both classes, in the order of their names. The NixOS hosts are the
    /// hosts the topology names.
    pub fn hosts(&self) -> impl Iterator<Item = &Host> {
        self.hosts.values()
    }

    /// Returns the guests of `hypervisor`: the hosts that run on it, in the order of their names.
    pub fn guests<'a>(&'a self, hypervisor: &'a Host) -> impl Iterator<Item = &'a Host> {
        let runs_on = |host: &&Host| {
            host.guest()
                .is_some_and(|guest| guest.hypervisor() == hypervisor.name())
        };
        self.hosts.values().filter(runs_on)
    }

    /// Returns the host `guest` runs on, when it is a guest.
    #[must_use]
    pub fn hypervisor(&self, guest: &Host) -> Option<&Host> {
        self.hosts.get(guest.guest()?.hypervisor())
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

    /// Returns the cluster's topology: each host's name and id, and the hosts of each role.
    #[must_use]
    pub fn topology(&self) -> &Topology {
        &self.topology
    }

    /// Returns the infrastructure directory the cluster sits in, less what its ignore files
    /// exclude, as it was read with the declaration.
    #[must_use]
    pub fn directory(&self) -> &FileSystemObject {
        &self.directory
    }

    /// Mints the credential the NixOS host `host` boots with, under `root`, naming the log's host
    /// and the relay `cluster.lock` pins.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `root` is other than the root `cluster.lock` was written under, and
    /// [`Error::Declared`] when `host` is a darwin host.
    pub fn credential(&self, root: &Seed<Root>, host: &Host) -> Result<Credential> {
        if host.class() == Class::Darwin {
            return Err(Error::declared(format!(
                "host `{}` is a darwin host, which holds no credential",
                host.name
            )));
        }
        self.cluster.verify(&root.child(&self.name))?;
        let names = Names {
            cluster: self.name.clone(),
            host: host.name.clone(),
        };
        Ok(Credential::new(
            root,
            names,
            self.cluster.log,
            self.cluster.relay.clone(),
        ))
    }
}

impl Manifest {
    /// Resolves the declaration under `root`, writes `cluster.lock` when it changed, and returns
    /// the cluster with every host resolved, as [`Declaration::open`] describes.
    pub(crate) fn lock(self, root: &Seed<Root>) -> Result<Declaration> {
        let cluster = root.child(&self.name);
        let locked = Lock::read(&self.dir)?;
        if let Some(locked) = &locked {
            locked.cluster.verify(&cluster)?;
        }
        let imports = self.walk()?;
        let declared = self.document.roles.log();
        let log = cluster.child(declared).id();
        if let Some(locked) = &locked
            && locked.cluster.log != log
        {
            let pinned = self
                .document
                .hosts
                .keys()
                .find(|host| cluster.child(host).id() == locked.cluster.log)
                .map_or_else(|| locked.cluster.log.to_string(), |name| format!("`{name}`"));
            return Err(Error::LogMoved {
                pinned,
                declared: declared.clone(),
            });
        }
        let relay = self.document.cluster.relay.clone();
        if let Some(locked) = &locked
            && locked.cluster.relay != relay
        {
            return Err(Error::RelayMoved {
                pinned: locked.cluster.relay.clone(),
                declared: relay,
            });
        }
        let hosts = locked
            .iter()
            .flat_map(|locked| &locked.hosts)
            .filter(|(host, _)| self.document.hosts.contains_key(*host))
            .map(|(host, version)| (host.clone(), version.clone()))
            .collect();
        let lock = Lock {
            cluster: Pinned {
                id: cluster.id(),
                log,
                relay,
            },
            hosts,
        };
        if locked.as_ref() != Some(&lock) {
            fs_err::write(self.dir.join(LOCK), lock.to_string())?;
        }
        Declaration::new(self, lock, root, &imports)
    }

    /// Resolves every host the declaration holds, of both classes, from the walked `imports`: each
    /// secret it reads is the one `rekey` returns for the host, the secret's source, and the
    /// associated data it is sealed with.
    fn hosts(
        &self,
        imports: &Imports,
        mut rekey: impl FnMut(&Name, &str, [&str; 2]) -> Result<RekeyedSecret>,
    ) -> Result<BTreeMap<Name, Host>> {
        let document = &self.document;
        let resolved = document.hosts.iter().map(|(name, declared)| {
            let platform = document.platform(name);
            let class = Class::from(platform);
            let mut rekey =
                |source: &str, associated_data: [&str; 2]| rekey(name, source, associated_data);
            let (modules, files) = composed(name, class, declared, imports, &mut rekey)?;
            let host = Host {
                name: name.clone(),
                platform,
                modules,
                users: declared.users.clone(),
                files,
                guest: declared.machine.guest().cloned(),
            };
            Ok((name.clone(), host))
        });
        resolved.collect()
    }
}

/// Returns what the imports of `declared`, the host `name` of `class`, compose from the walked
/// `imports`: the modules, and the managed files, each secret the one `rekey` returns.
fn composed(
    name: &Name,
    class: Class,
    declared: &Declared,
    imports: &Imports,
    rekey: Rekey<'_>,
) -> Result<(Vec<String>, Vec<File>)> {
    let files = file::files(name, class, declared, imports, rekey)?;
    let modules = declared
        .imports(name, class)
        .flat_map(|import| imports[import].modules.iter().cloned())
        .collect();
    Ok((modules, files))
}
