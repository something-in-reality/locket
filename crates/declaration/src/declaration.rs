//! [`Declaration`], a locket resolved onto every host.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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

/// A locket, resolved onto every host, with the directory it sits in.
///
/// A `Declaration` exists only if the locket's file parses, its tree walks and every host composes.
/// Each [`Host`] holds what it composes, each secret rekeyed under the host's seed. A darwin host
/// may hold `log` and `object` but not `builder`. The log's seed is sealed to the host that holds
/// `log`.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
/// use declaration::Declaration;
///
/// let root = Seed::<Root>::read("root.seed")?;
/// let declaration = Declaration::open("infrastructure/locket.toml", &root)?;
/// for host in declaration.hosts() {
///     println!("{} ({}): {} files", host.name(), host.platform(), host.files().len());
/// }
/// # Ok::<(), declaration::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    name: Name,
    file: PathBuf,
    cluster: Pinned,
    nixpkgs: FlakeRef,
    nix_darwin: Option<FlakeRef>,
    locket: FlakeRef,
    topology: Topology,
    hosts: BTreeMap<Name, Host>,
    log: Sealed,
    directory: FileSystemObject,
}

impl Declaration {
    /// Reads the locket at `path`, `locket.toml` or `chain/<name>.toml`, and its directory, and
    /// resolves every host under `root`.
    ///
    /// Every id derives from `root` and the declaration. Each secret a host reads is opened under
    /// `root` and sealed under the host's seed; sealing is deterministic, so an unchanged secret
    /// seals to unchanged bytes.
    ///
    /// # Errors
    ///
    /// - [`Error::Io`] or [`Error::Ignore`] if a file cannot be read.
    /// - [`Error::Toml`] if the cluster's file breaks its grammar.
    /// - [`Error::Declared`] if the declaration does not resolve: the path is not a cluster's, a
    ///   relation fails, an import does not walk, a host does not compose, or a secret does not
    ///   open under `root`.
    pub fn open(path: impl AsRef<Path>, root: &Seed<Root>) -> Result<Declaration> {
        Manifest::open(path)?.resolve(root)
    }

    /// Returns the cluster `manifest` declares, pinned as `lock`, with every host resolved from
    /// the walked `imports` under `root`.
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
        let declared = &document.locket;
        let pinned = Pinned::derive(&cluster, declared.relay.clone());
        Ok(Declaration {
            log: cluster.seal_log(document.roles.log()),
            nixpkgs: declared.nixpkgs.clone(),
            nix_darwin: declared.nix_darwin.clone(),
            locket: declared.locket.clone(),
            topology: Topology::new(ids, document.roles.clone())?,
            name: manifest.name,
            file: manifest.file,
            cluster: pinned,
            hosts,
            directory: manifest.directory,
        })
    }

    /// Returns the locket's name.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the locket's file, `locket.toml` or `chain/<name>.toml`, relative to the top of
    /// its directory.
    #[must_use]
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Returns the cluster's id.
    #[must_use]
    pub fn id(&self) -> Id<identity::Cluster> {
        self.cluster.id
    }

    /// Returns the [`Membership`](crate::Membership) each of the cluster's hosts holds.
    #[must_use]
    pub fn membership(&self) -> Membership {
        Membership::new(self.name.clone(), self.cluster.clone())
    }

    /// Returns `[locket] nixpkgs`: the flake reference of the nixpkgs the hosts build from.
    #[must_use]
    pub fn nixpkgs(&self) -> &FlakeRef {
        &self.nixpkgs
    }

    /// Returns `[locket] nix-darwin`: the flake reference of the nix-darwin the darwin hosts
    /// compose with, stated by a cluster with a darwin host.
    #[must_use]
    pub fn nix_darwin(&self) -> Option<&FlakeRef> {
        self.nix_darwin.as_ref()
    }

    /// Returns `[locket] locket`: where locket's commits are fetched from, without a revision.
    #[must_use]
    pub fn locket(&self) -> &FlakeRef {
        &self.locket
    }

    /// Returns the log's seed sealed to the host that holds `log`.
    #[must_use]
    pub fn log(&self) -> &Sealed {
        &self.log
    }

    /// Returns every host, of both classes, in the order of their names.
    pub fn hosts(&self) -> impl Iterator<Item = &Host> {
        self.hosts.values()
    }

    /// Returns the guests of `hypervisor`, in the order of their names.
    pub fn guests<'a>(&'a self, hypervisor: &'a Host) -> impl Iterator<Item = &'a Host> {
        let runs_on = |host: &&Host| matches!(host.machine(), Machine::Guest(guest) if guest.hypervisor() == hypervisor.name());
        self.hosts.values().filter(runs_on)
    }

    /// Returns the host `guest` runs on, if it is a guest.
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
    /// [`Error::UnknownHost`] if the cluster declares no such host.
    pub fn host(&self, name: &Name) -> Result<&Host> {
        self.hosts.get(name).ok_or_else(|| Error::UnknownHost {
            locket: self.name.clone(),
            host: name.clone(),
        })
    }

    /// Returns the cluster's topology: each host's name and id, and the hosts of each role.
    #[must_use]
    pub fn topology(&self) -> &Topology {
        &self.topology
    }

    /// Returns the declaration's directory, less what its ignore files exclude, as it was read.
    #[must_use]
    pub fn directory(&self) -> &FileSystemObject {
        &self.directory
    }

    /// Mints the credential NixOS host `host` boots with, under `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] if `root` is not the root the declaration was opened under, and
    /// [`Error::Declared`] if `host` is a darwin host.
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
    /// Resolves every host under `root`, as [`Declaration::open`] describes.
    pub(crate) fn resolve(self, root: &Seed<Root>) -> Result<Declaration> {
        let imports = self.walk()?;
        Declaration::new(self, root, &imports)
    }

    /// Resolves every host from the walked `imports`, each secret rekeyed by `rekey`.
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
            let secrets = file::secrets(name, declared, imports, &mut rekey)?;
            let host = Host {
                name: name.clone(),
                platform,
                modules,
                users: declared.users.clone(),
                files,
                secrets,
                state_version: declared.state_version.clone(),
                machine: declared.machine.clone(),
                ports: declared.ports.clone(),
            };
            Ok((name.clone(), host))
        });
        resolved.collect()
    }
}

/// Returns the modules and managed files the imports of host `name`, `declared`, compose from the
/// walked `imports`, each secret rekeyed by `rekey`.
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
