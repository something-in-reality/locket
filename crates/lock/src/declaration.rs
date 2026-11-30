//! [`Declaration`]: a cluster's declaration and its pinned identity, read together, held to each
//! other, and resolved onto every host under the root seed. [`Manifest::lock`] writes
//! `cluster.lock` when it changed, and opens the declaration.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use identity::{Credential, Id, Name, Names, RelayUrl, Root, Seed};
use nix::FileSystemObject;
use protocol::process::{File, RekeyedSecret};
use protocol::{Role, Topic, Topology};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::file::{self, Rekey};
use crate::host::{Class, Declared, Host};
use crate::manifest::{self, CLUSTERS, Manifest};
use crate::resolution::{LOCK, Lock};
use crate::secret::{PROVIDERS, SUFFIX, Secret, sealed_stem};
use crate::tree::{self, Imports};

/// A cluster's declaration with its pinned identity: `cluster.toml` and `cluster.lock`, read
/// together and resolved onto every host, with the infra directory it sits in.
///
/// A `Declaration` exists only if the declaration parses, its tree walks, every host composes, and
/// `cluster.lock` holds to it: an id for the cluster and every host, and the log's host. Each
/// [`Host`], of either class, holds what it composes, each secret it reads as a secret rekeyed
/// under the host's seed, and the topology names every host. [`Manifest::lock`] returns one.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
/// use lock::Manifest;
///
/// let root = Seed::<Root>::load("root.seed")?;
/// let declaration = Manifest::open("infra/clusters/dev")?.lock(&root)?;
/// for host in declaration.hosts() {
///     println!("{} ({}): {} files", host.name(), host.platform(), host.files().len());
/// }
/// # Ok::<(), lock::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    name: Name,
    id: Id<identity::Cluster>,
    log: Id<identity::Host>,
    belmont: nix::FlakeRef,
    state_version: String,
    relay: Option<RelayUrl>,
    topology: Topology,
    hosts: BTreeMap<Name, Host>,
    providers: provision::Declaration,
    directory: FileSystemObject,
}

impl Declaration {
    /// Returns the cluster `manifest` declares with its pinned identity `lock`, under `root`, from
    /// the walked `imports`: resolves every host, and seals each secret a host reads under the
    /// host's seed.
    fn new(manifest: Manifest, lock: Lock, root: &Seed<Root>, imports: &Imports) -> Result<Self> {
        let cluster = root.child(&manifest.name);
        let mut plaintexts: BTreeMap<String, Zeroizing<Vec<u8>>> = BTreeMap::new();
        let hosts = manifest.hosts(
            imports,
            |name| cluster.child(name).id(),
            |host, source, associated_data| {
                if !plaintexts.contains_key(source) {
                    let opened = source.parse::<Secret>()?.open(root, &manifest.directory)?;
                    plaintexts.insert(source.to_owned(), opened);
                }
                let seed = cluster.child(host);
                Ok(RekeyedSecret {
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
        let providers = manifest.providers(lock.cluster)?;
        // The topics the declaration's features own, each with the hosts that write it.
        let topics = BTreeMap::<Topic, BTreeSet<Name>>::new();
        Ok(Declaration {
            providers,
            belmont: document.cluster.belmont.clone(),
            state_version: document.cluster.state_version.clone(),
            relay: lock.relay.clone(),
            topology: Topology::new(ids, document.roles.clone(), topics)?,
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

    /// Returns the cluster's id. Public for `tests/lock.rs`, which holds it to the root seed.
    #[must_use]
    pub fn id(&self) -> Id<identity::Cluster> {
        self.id
    }

    /// Returns `[cluster] belmont`: where belmont's commits are fetched from, without a revision.
    #[must_use]
    pub fn belmont(&self) -> &nix::FlakeRef {
        &self.belmont
    }

    /// Returns the NixOS release the NixOS hosts' state follows, their `system.stateVersion`.
    #[must_use]
    pub fn state_version(&self) -> &str {
        &self.state_version
    }

    /// Returns the relay the cluster's endpoints use, as `cluster.lock` pins it, or `None` for
    /// n0's relays and lookup.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.relay.as_ref()
    }

    /// Returns every host, of both classes, the hosts the topology names, in the order of their
    /// names.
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

    /// Returns the builder that builds `host`'s system: the first builder whose own platform is
    /// the host's, else, for a NixOS host, the first NixOS builder, which builds it under
    /// emulation. `None` when no builder can build it.
    #[must_use]
    pub fn builder(&self, host: &Host) -> Option<&Host> {
        manifest::builder(self.topology.roles(), host.platform, |name| {
            self.hosts[name].platform
        })
        .map(|name| &self.hosts[name])
    }

    /// Returns whether a new machine for `host` boots its own image, which carries its closure:
    /// whether no running host could build or serve its first closure. That is so when it holds
    /// the log, is an object host, or builds its own system, or when no builder can build it.
    #[must_use]
    pub fn boots_own_image(&self, host: &Host) -> bool {
        let mut held = self.topology.roles().held(host.name());
        held.any(|role| matches!(role, Role::Log | Role::Object))
            || self
                .builder(host)
                .is_none_or(|builder| builder.name() == host.name())
    }

    /// Returns the cluster's provider accounts, each token sealed, and each host's instance.
    #[must_use]
    pub fn providers(&self) -> &provision::Declaration {
        &self.providers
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

    /// Mints the credential `host` boots with, under `root`, naming the log's host and the
    /// relay `cluster.lock` pins.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `root` is other than the root `cluster.lock` was written under.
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
        Ok(Credential::new(root, names, self.log, self.relay.clone()))
    }
}

impl Manifest {
    /// Resolves the declaration under `root`, writes `cluster.lock` when it changed, and returns
    /// the cluster with every host resolved.
    ///
    /// Every id derives from `root`. The log's host and the relay are the ones the first lock
    /// pins. Each secret a host reads is opened under `root` and sealed under the host's seed as
    /// the host resolves; sealing is deterministic, so an unchanged secret seals to unchanged
    /// bytes.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `cluster.lock` records the cluster under another root,
    /// [`Error::LogMoved`] when `[roles] log` names another host than `cluster.lock` pins,
    /// [`Error::RelayMoved`] when `[cluster] relay` names another relay than `cluster.lock` pins,
    /// [`Error::Declared`] when an import fails to walk, a host fails to compose or a secret
    /// fails to open under `root`, [`Error::Io`] when a file fails to read or write, and
    /// [`Error::Version`] and [`Error::Toml`] when `cluster.lock` fails to read.
    pub fn lock(self, root: &Seed<Root>) -> Result<Declaration> {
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
        let imports = self.walk()?;
        let declared = self.document.roles.log();
        let log = cluster.child(declared).id();
        if let Some(locked) = &locked
            && locked.log != log
        {
            let pinned = self
                .document
                .hosts
                .keys()
                .find(|host| cluster.child(host).id() == locked.log)
                .map_or_else(|| locked.log.to_string(), |name| format!("`{name}`"));
            return Err(Error::LogMoved {
                pinned,
                declared: declared.clone(),
            });
        }
        let relay = self.document.cluster.relay.clone();
        if let Some(locked) = &locked
            && locked.relay != relay
        {
            return Err(Error::RelayMoved {
                pinned: locked.relay.clone(),
                declared: relay,
            });
        }
        let lock = Lock {
            cluster: cluster.id(),
            log,
            relay,
        };
        let mut manifest = self;
        if locked.as_ref() != Some(&lock) {
            let text = lock.to_string();
            fs_err::write(manifest.dir.join(LOCK), &text)?;
            let relative = Path::new(CLUSTERS).join(manifest.name.as_str()).join(LOCK);
            tree::write_within(&mut manifest.directory, &relative, text.into_bytes());
        }
        Declaration::new(manifest, lock, root, &imports)
    }

    /// Returns the cluster's provider accounts, read from `clusters/<name>/providers/`, each
    /// `<provider>/<account>.toml` with its token `<account>.secret` sealed, and each NixOS
    /// host's instance; `id` is the cluster's.
    fn providers(&self, id: Id<identity::Cluster>) -> Result<provision::Declaration> {
        let dir = Path::new(CLUSTERS).join(self.name.as_str()).join(PROVIDERS);
        let refused = |path: &Path| {
            Error::declared(format!(
                "expected {}/<provider>/<account>.toml and <account>.secret, found {}",
                dir.display(),
                path.display()
            ))
        };
        let mut files = Vec::new();
        if let Some(object) = tree::within(&self.directory, &dir) {
            let FileSystemObject::Directory(providers) = object else {
                return Err(refused(&dir));
            };
            for (provider, object) in providers {
                let path = dir.join(provider);
                let (Some(provider), FileSystemObject::Directory(entries)) =
                    (provider.to_str(), object)
                else {
                    return Err(refused(&path));
                };
                for (file, object) in entries {
                    let path = path.join(file);
                    let FileSystemObject::Regular { contents, .. } = object else {
                        return Err(refused(&path));
                    };
                    let file = file.to_str().ok_or_else(|| refused(&path))?;
                    if let Some(account) = file.strip_suffix(".toml") {
                        let text = std::str::from_utf8(contents).map_err(|_| refused(&path))?;
                        let token = match entries
                            .get(std::ffi::OsStr::new(&format!("{account}{SUFFIX}")))
                        {
                            Some(FileSystemObject::Regular { contents, .. }) => {
                                Some(contents.as_slice())
                            }
                            _ => None,
                        };
                        files.push(provision::Source {
                            provider,
                            account,
                            text,
                            token,
                        });
                    } else if sealed_stem(file).is_none_or(|account| {
                        !entries.contains_key(std::ffi::OsStr::new(&format!("{account}.toml")))
                    }) {
                        return Err(refused(&path));
                    }
                }
            }
        }
        let instances = self
            .document
            .hosts
            .iter()
            .filter_map(|(name, host)| Some((name.clone(), host.instance.clone()?)))
            .collect();
        Ok(provision::Declaration::new(
            &self.name, id, files, instances,
        )?)
    }

    /// Resolves every host the declaration holds, of both classes, from the walked `imports`: its
    /// id is the one `id` returns, and each secret it reads is the one `rekey` returns for the
    /// host, the secret's source, and the associated data it is sealed with.
    fn hosts(
        &self,
        imports: &Imports,
        id: impl Fn(&Name) -> Id<identity::Host>,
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
                id: id(name),
                platform,
                emulated_systems: document.emulated_systems(name),
                modules,
                users: declared.users.clone(),
                files,
                guest: declared.guest.clone(),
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
        .imports()
        .flat_map(|import| imports[(import.root, import.name)].modules.iter().cloned())
        .collect();
    Ok((modules, files))
}
