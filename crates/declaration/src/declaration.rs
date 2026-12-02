//! [`Declaration`]: a cluster's declaration, resolved onto every host under the root seed, with the
//! identity its ids derive to.

use std::collections::BTreeMap;
use std::path::Path;

use identity::{Credential, Id, Name, Names, Root, Sealed, Seed};
use nix::{FileSystemObject, FlakeRef};
use protocol::Topology;
use protocol::process::{File, RekeyedSecret};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::file::{self, Rekey};
use crate::host::{Class, Declared, Host, Machine};
use crate::manifest::Manifest;
use crate::membership::{Membership, Pinned};
use crate::secret::Secret;
use crate::tree::Imports;

/// A cluster's declaration, read and resolved onto every host, with the declaration's directory it
/// sits in.
///
/// A `Declaration` exists only if the declaration parses, its tree walks and every host composes.
/// Each [`Host`], of either class, holds what it composes and each secret it reads as a secret
/// rekeyed under the host's seed. The topology names every host by its id; a darwin host holds
/// `log` and `object` but no `builder`. The log's seed is sealed to the host that holds `log`.
/// [`Declaration::open`] returns one.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
/// use declaration::Declaration;
///
/// let root = Seed::<Root>::read("root.seed")?;
/// let declaration = Declaration::open("declaration/clusters/dev.toml", &root)?;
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
    topology: Topology,
    hosts: BTreeMap<Name, Host>,
    log: Sealed,
    directory: FileSystemObject,
}

impl Declaration {
    /// Reads the declaration of the cluster at `path`, which is `<declaration>/clusters/<name>.toml`,
    /// with the declaration's directory it sits in, resolves it under `root`, and returns the
    /// cluster with every host resolved.
    ///
    /// Every id derives from `root` and the declaration: the cluster's, each host's, and the
    /// log's, which the cluster's seed derives whichever host holds the log. Each secret a host reads is opened under `root` and sealed under the host's
    /// seed as the host resolves; sealing is deterministic, so an unchanged secret seals to
    /// unchanged bytes.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Ignore`] when a file fails to read, [`Error::Toml`] when the
    /// cluster's file breaks its grammar, and [`Error::Declared`] when the path is no cluster's,
    /// the declaration's relations fail to hold, an import fails to walk, a host fails to compose
    /// or a secret fails to open under `root`.
    pub fn open(path: impl AsRef<Path>, root: &Seed<Root>) -> Result<Declaration> {
        Manifest::open(path)?.resolve(root)
    }

    /// Returns the cluster `manifest` declares with its pinned identity `lock`, under `root`, from
    /// the walked `imports`: resolves every host, and seals each secret a host reads under the
    /// host's seed.
    fn new(manifest: Manifest, root: &Seed<Root>, imports: &Imports) -> Result<Self> {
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
            .hosts
            .keys()
            .map(|name| (name.clone(), cluster.child(name).id()))
            .collect();
        let declared = &document.cluster;
        let pinned = Pinned::derive(&cluster, declared.relay.clone());
        Ok(Declaration {
            log: cluster.seal_log(document.roles.log()),
            nixpkgs: declared.nixpkgs.clone(),
            nix_darwin: declared.nix_darwin.clone(),
            belmont: declared.belmont.clone(),
            topology: Topology::new(ids, document.roles.clone())?,
            name: manifest.name,
            cluster: pinned,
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

    /// Returns the log's seed sealed to the host that holds `log`, which its process opens to
    /// serve the log.
    #[must_use]
    pub fn log(&self) -> &Sealed {
        &self.log
    }

    /// Returns every host, of both classes, in the order of their names: the hosts the topology
    /// names.
    pub fn hosts(&self) -> impl Iterator<Item = &Host> {
        self.hosts.values()
    }

    /// Returns the guests of `hypervisor`: the hosts that run on it, in the order of their names.
    pub fn guests<'a>(&'a self, hypervisor: &'a Host) -> impl Iterator<Item = &'a Host> {
        let runs_on = |host: &&Host| matches!(host.machine(), Machine::Guest(guest) if guest.hypervisor() == hypervisor.name());
        self.hosts.values().filter(runs_on)
    }

    /// Returns the host `guest` runs on, when it is a guest.
    #[must_use]
    pub fn hypervisor(&self, guest: &Host) -> Option<&Host> {
        let Machine::Guest(guest) = guest.machine() else {
            return None;
        };
        self.hosts.get(guest.hypervisor())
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

    /// Returns the declaration's directory the cluster sits in, less what its ignore files
    /// exclude, as it was read with the declaration.
    #[must_use]
    pub fn directory(&self) -> &FileSystemObject {
        &self.directory
    }

    /// Mints the credential the NixOS host `host` boots with, under `root`, naming the log's id
    /// and the relay the cluster declares.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `root` is other than the root the declaration was opened under, and
    /// [`Error::Declared`] when `host` is a darwin host.
    pub fn credential(&self, root: &Seed<Root>, host: &Host) -> Result<Credential> {
        if host.class() == Class::Darwin {
            return Err(Error::declared(format!(
                "no credential for Mac `{}`",
                host.name
            )));
        }
        self.cluster.verify(&root.child(&self.name))?;
        let names = Names {
            cluster: self.name.clone(),
            host: host.name.clone(),
        };
        Ok(Credential::new(root, names, self.cluster.relay.clone()))
    }
}

impl Manifest {
    /// Resolves the declaration under `root`, and returns the cluster with every host resolved, as
    /// [`Declaration::open`] describes.
    pub(crate) fn resolve(self, root: &Seed<Root>) -> Result<Declaration> {
        let imports = self.walk()?;
        Declaration::new(self, root, &imports)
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
            let mut rekey =
                |source: &str, associated_data: [&str; 2]| rekey(name, source, associated_data);
            let (modules, files) = composed(name, declared, imports, &mut rekey)?;
            let host = Host {
                name: name.clone(),
                platform,
                modules,
                users: declared.users.clone(),
                files,
                state_version: declared.state_version.clone(),
                machine: declared.machine.clone(),
                ports: declared.ports.clone(),
            };
            Ok((name.clone(), host))
        });
        resolved.collect()
    }
}

/// Returns what the imports of `declared`, the host `name`, compose from the walked `imports`:
/// the modules, and the managed files, each secret the one `rekey` returns.
fn composed(
    name: &Name,
    declared: &Declared,
    imports: &Imports,
    rekey: Rekey<'_>,
) -> Result<(Vec<String>, Vec<File>)> {
    let files = file::files(name, declared, imports, rekey)?;
    let modules = declared
        .imports()
        .flat_map(|import| imports[import].modules.iter().cloned())
        .collect();
    Ok((modules, files))
}
