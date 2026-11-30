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
use provision::Provider;
use secrecy::SecretString;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::file::{self, Rekey};
use crate::host::{Class, Declared, Host};
use crate::manifest::{CLUSTERS, Manifest};
use crate::resolution::{LOCK, Lock, StateVersion};
use crate::secret::{DEFAULT, PROVIDERS, Secret, TOKEN};
use crate::tree::{self, Imports};

/// A cluster's declaration with its pinned identity: `cluster.toml` and `cluster.lock`, read
/// together and resolved onto every host, with the infra directory it sits in.
///
/// A `Declaration` exists only if the declaration parses, its tree walks, every host composes, and
/// `cluster.lock` holds to it: an id for the cluster and the log's host. Each [`Host`], of either
/// class, holds what it composes and each secret it reads as a secret rekeyed under the host's
/// seed. The topology names every NixOS host by its id: those are the hosts of the cluster. A
/// darwin host is in no topology. [`Declaration::open`] returns one.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
/// use lock::Declaration;
///
/// let root = Seed::<Root>::load("root.seed")?;
/// let declaration = Declaration::open("infra/clusters/dev", &root)?;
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
    nixpkgs: FlakeRef,
    nix_darwin: Option<FlakeRef>,
    belmont: FlakeRef,
    relay: Option<RelayUrl>,
    state_versions: BTreeMap<Name, StateVersion>,
    topology: Topology,
    hosts: BTreeMap<Name, Host>,
    providers: provision::Declaration,
    directory: FileSystemObject,
}

impl Declaration {
    /// Reads the declaration of the cluster at `dir`, which is `<infra>/clusters/<name>`, with the
    /// infra directory it sits in, resolves it under `root`, writes `cluster.lock` when it changed,
    /// and returns the cluster with every host resolved.
    ///
    /// Every id derives from `root`. The log's host and the relay are the ones the first lock
    /// pins. `cluster.lock` keeps the state version of each host the declaration declares and
    /// drops the others', so a host removed and declared again is new to it. Each secret a host reads is opened under `root` and sealed under the host's seed as
    /// the host resolves; sealing is deterministic, so an unchanged secret seals to unchanged
    /// bytes.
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
        let providers = manifest.providers(lock.cluster)?;
        // The topics the declaration's features own, each with the hosts that write it.
        let topics = BTreeMap::<Topic, BTreeSet<Name>>::new();
        let cluster = &document.cluster;
        Ok(Declaration {
            providers,
            nixpkgs: cluster.nixpkgs.clone(),
            nix_darwin: cluster.nix_darwin.clone(),
            belmont: cluster.belmont.clone(),
            relay: lock.relay.clone(),
            state_versions: lock.hosts,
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
                cluster: self.id,
                log: self.log,
                relay: self.relay.clone(),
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
        self.relay.as_ref()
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

    /// Returns the provider accounts and each host's instance.
    #[must_use]
    pub fn providers(&self) -> &provision::Declaration {
        &self.providers
    }

    /// Opens each provider account's client with its provider's token,
    /// `providers/<provider>/token.secret`, opened under `root`. An account whose
    /// provider's token is missing, fails to open or fails to read as text is held with why.
    /// Each provider's token is opened once.
    #[must_use]
    pub fn accounts(&self, root: &Seed<Root>) -> provision::Accounts {
        let mut opened = BTreeMap::new();
        self.providers.open(|provider| {
            opened
                .entry(provider)
                .or_insert_with(|| self.token(root, provider))
                .clone()
        })
    }

    /// Opens `provider`'s token under `root`, or returns why it fails to open.
    fn token(&self, root: &Seed<Root>, provider: Provider) -> Result<SecretString, String> {
        let secret = Secret::token(provider);
        let opened = secret.open(root, &self.directory).map_err(|error| {
            std::iter::successors(Some(&error as &dyn std::error::Error), |e| e.source())
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(": ")
        })?;
        let text = std::str::from_utf8(&opened)
            .map_err(|_| format!("reading the token {secret}: expected text, found other bytes"))?;
        Ok(SecretString::from(text.to_owned()))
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

    /// Mints the credential the NixOS host `host` boots with, under `root`, naming the log's host
    /// and the relay `cluster.lock` pins.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `root` is other than the root `cluster.lock` was written under, and
    /// [`Error::Declared`] when `host` is a darwin host, which is no host of the cluster.
    pub fn credential(&self, root: &Seed<Root>, host: &Host) -> Result<Credential> {
        if host.class() == Class::Darwin {
            return Err(Error::declared(format!(
                "host `{}` is a darwin host, which holds no credential",
                host.name
            )));
        }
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
    /// the cluster with every host resolved, as [`Declaration::open`] describes.
    pub(crate) fn lock(self, root: &Seed<Root>) -> Result<Declaration> {
        let cluster = root.child(&self.name);
        let locked = Lock::read(&self.dir)?;
        if let Some(locked) = &locked {
            locked.verify(&cluster)?;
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
        let hosts = locked
            .iter()
            .flat_map(|locked| &locked.hosts)
            .filter(|(host, _)| self.document.hosts.contains_key(*host))
            .map(|(host, version)| (host.clone(), version.clone()))
            .collect();
        let lock = Lock {
            cluster: cluster.id(),
            log,
            relay,
            hosts,
        };
        if locked.as_ref() != Some(&lock) {
            fs_err::write(self.dir.join(LOCK), lock.to_string())?;
        }
        Declaration::new(self, lock, root, &imports)
    }

    /// Returns the provider accounts every cluster of the infra directory shares, read from
    /// `providers/` at its root: each provider's directory holds its sealed token,
    /// `token.secret`, which [`Declaration::accounts`] opens, and its accounts, each a directory
    /// of `default.toml` and one `<name>.toml` per thing; and each NixOS host's instance; `id` is
    /// the cluster's. A `providers/` directory within the cluster's is refused.
    fn providers(&self, id: Id<identity::Cluster>) -> Result<provision::Declaration> {
        let stray = Path::new(CLUSTERS).join(self.name.as_str()).join(PROVIDERS);
        if tree::within(&self.directory, &stray).is_some() {
            return Err(Error::declared(format!(
                "expected the provider accounts at {PROVIDERS}/, the infra directory's root, \
                 which every cluster shares, found {}/",
                stray.display()
            )));
        }
        let dir = Path::new(PROVIDERS);
        let refused = |path: &Path| {
            Error::declared(format!(
                "expected {}/<provider>/{TOKEN} and <provider>/<account>/{DEFAULT}.toml with \
                 <name>.toml beside it, found {}",
                dir.display(),
                path.display()
            ))
        };
        let mut accounts = Vec::new();
        if let Some(object) = tree::within(&self.directory, dir) {
            let FileSystemObject::Directory(providers) = object else {
                return Err(refused(dir));
            };
            for (provider, object) in providers {
                let path = dir.join(provider);
                let (Some(provider), FileSystemObject::Directory(entries)) =
                    (provider.to_str(), object)
                else {
                    return Err(refused(&path));
                };
                if provider.parse::<Provider>().is_err() {
                    return Err(Error::declared(format!(
                        "expected each directory of {}/ to name a provider belmont provisions, \
                         found `{provider}`",
                        dir.display()
                    )));
                }
                for (name, object) in entries {
                    let path = path.join(name);
                    let name = name.to_str().ok_or_else(|| refused(&path))?;
                    match object {
                        FileSystemObject::Regular { .. } if name == TOKEN => {}
                        FileSystemObject::Directory(files) => {
                            let mut default = None;
                            let mut things = BTreeMap::new();
                            for (file, object) in files {
                                let path = path.join(file);
                                let (Some(stem), FileSystemObject::Regular { contents, .. }) = (
                                    file.to_str()
                                        .and_then(|file| file.strip_suffix(".toml"))
                                        .filter(|stem| !stem.is_empty()),
                                    object,
                                ) else {
                                    return Err(refused(&path));
                                };
                                let text =
                                    std::str::from_utf8(contents).map_err(|_| refused(&path))?;
                                if stem == DEFAULT {
                                    default = Some(text);
                                } else {
                                    things.insert(stem, text);
                                }
                            }
                            let default = default
                                .ok_or_else(|| refused(&path.join(format!("{DEFAULT}.toml"))))?;
                            accounts.push(provision::Source {
                                provider,
                                account: name,
                                default,
                                files: things,
                            });
                        }
                        _ => return Err(refused(&path)),
                    }
                }
            }
        }
        let instances = self
            .document
            .hosts
            .iter()
            .filter_map(|(name, host)| Some((name.clone(), host.machine.instance()?.clone())))
            .collect();
        Ok(provision::Declaration::new(
            &self.name, id, accounts, instances,
        )?)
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
