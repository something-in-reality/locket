//! [`Locket`], a locket resolved onto every host.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use identity::{Credential, Id, Name, Names, Root, Sealed, Seed};
use nix::{FileSystemObject, FlakeRef};
use provider::Table;
use zeroize::Zeroizing;

use crate::accounts::Accounts;
use crate::error::{Error, Result};
use crate::file;
use crate::host::{Class, Host};
use crate::manifest::Manifest;
use crate::membership::{Membership, Pinned};
use crate::secret::{self, RekeyedSecret, Secret};

/// A locket, resolved onto every host, with the directory it sits in.
///
/// A `Locket` exists only if the locket's file parses, its tree walks and every host resolves.
/// Each [`Host`] holds the parts and files it takes, and every secret of the locket it may read,
/// rekeyed under its seed.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
/// use declaration::Locket;
///
/// let root = Seed::<Root>::read("root.seed")?;
/// let locket = Locket::open("infrastructure/locket.toml", &root)?;
/// for host in locket.hosts() {
///     println!("{} ({}): {} files", host.name(), host.system(), host.files().len());
/// }
/// # Ok::<(), declaration::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Locket {
    name: Name,
    file: PathBuf,
    top: PathBuf,
    pinned: Pinned,
    nixpkgs: FlakeRef,
    nix_darwin: Option<FlakeRef>,
    modules: Vec<String>,
    store: Vec<Name>,
    bucket: Option<Table>,
    hosts: BTreeMap<Name, Host>,
    secrets: Vec<Secret>,
    log: Sealed,
    directory: FileSystemObject,
}

impl Locket {
    /// Reads the locket at `path`, `locket.toml` or `chain/<name>.toml`, and its directory, and
    /// resolves every host under `root`.
    ///
    /// Every id derives from `root` and the locket's names. Each secret a host may read
    /// ([`Readable`](crate::Readable)) is opened under `root` and sealed under the host's seed;
    /// sealing is deterministic, so an unchanged secret seals to unchanged bytes.
    ///
    /// # Errors
    ///
    /// - [`Error::Io`] or [`Error::Ignore`] if a file cannot be read.
    /// - [`Error::Toml`] if the locket's file breaks its grammar.
    /// - [`Error::Declared`] if the locket does not resolve: the path is not a locket's, a
    ///   relation fails, an import does not walk, or a secret does not open under `root`.
    pub fn open(path: impl AsRef<Path>, root: &Seed<Root>) -> Result<Locket> {
        let manifest = Manifest::open(path)?;
        let imports = manifest.walk()?;
        let locket = root.child(&manifest.name);
        let secrets = secret::secrets(&manifest.directory)?;
        let mut plaintexts: BTreeMap<String, Zeroizing<Vec<u8>>> = BTreeMap::new();
        let document = &manifest.document;
        let declared = &document.locket;
        let mut hosts = BTreeMap::new();
        for (name, host) in &document.hosts {
            let seed = locket.child(name);
            let readable = secret::readable(name, &secrets, host.imports())?;
            let readable = readable.try_map(|secret, placement| {
                let source = secret.to_string();
                if !plaintexts.contains_key(&source) {
                    let opened = secret.open(root, &manifest.directory)?;
                    plaintexts.insert(source.clone(), opened);
                }
                let associated_data = [source.clone(), placement];
                Ok(RekeyedSecret {
                    sealed: seed.seal(
                        &associated_data.each_ref().map(String::as_bytes),
                        &plaintexts[&source],
                    ),
                    associated_data,
                })
            })?;
            let resolved = Host {
                name: name.clone(),
                id: seed.id(),
                system: host.system,
                machine: host.machine.clone(),
                description: host.description.as_ref().map(|d| d.as_str().to_owned()),
                modules: host
                    .imports()
                    .flat_map(|import| imports[import].modules.iter().cloned())
                    .collect(),
                users: host.users.clone(),
                files: file::files(name, host, &imports)?,
                secrets: readable,
                state_version: declared.state_version.of(Class::from(host.system)),
            };
            hosts.insert(name.clone(), resolved);
        }
        let store = document.roles.store.clone();
        Ok(Locket {
            log: locket.seal_log(&store[0]),
            pinned: Pinned::derive(&locket, declared.relay.clone()),
            nixpkgs: declared.nixpkgs.clone(),
            nix_darwin: declared.nix_darwin.clone(),
            modules: manifest
                .modules()
                .flat_map(|import| imports[import].modules.iter().cloned())
                .collect(),
            bucket: declared.bucket.clone(),
            store,
            hosts,
            secrets,
            name: manifest.name,
            file: manifest.file,
            top: manifest.top,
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

    /// Returns the top of the locket's directory.
    #[must_use]
    pub fn top(&self) -> &Path {
        &self.top
    }

    /// Returns the locket's id.
    #[must_use]
    pub fn id(&self) -> Id<identity::Locket> {
        self.pinned.id
    }

    /// Returns the [`Membership`] each of the locket's hosts holds.
    #[must_use]
    pub fn membership(&self) -> Membership {
        Membership::new(self.name.clone(), self.pinned.clone())
    }

    /// Returns `[locket] nixpkgs`: the flake reference of the nixpkgs the hosts build from.
    #[must_use]
    pub fn nixpkgs(&self) -> &FlakeRef {
        &self.nixpkgs
    }

    /// Returns `[locket] nix-darwin`: the flake reference of the nix-darwin the darwin hosts
    /// compose with, stated by a locket with a darwin host.
    #[must_use]
    pub fn nix_darwin(&self) -> Option<&FlakeRef> {
        self.nix_darwin.as_ref()
    }

    /// Returns the parts of the modules `[locket] modules` lists, declaration-relative, whose
    /// `locket` module states what the locket requires beside its hosts.
    #[must_use]
    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    /// Returns the hosts that hold the log and the blob store, `[roles] store`: the first holds
    /// the log.
    #[must_use]
    pub fn store(&self) -> &[Name] {
        &self.store
    }

    /// Returns `[locket] bucket`, the object storage behind the blob store, under its kind.
    #[must_use]
    pub fn bucket(&self) -> Option<&Table> {
        self.bucket.as_ref()
    }

    /// Returns the log's seed sealed to the first `store` host.
    #[must_use]
    pub fn log(&self) -> &Sealed {
        &self.log
    }

    /// Returns every host, in the order of their names.
    pub fn hosts(&self) -> impl Iterator<Item = &Host> {
        self.hosts.values()
    }

    /// Returns the host `name`.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownHost`] if the locket declares no such host.
    pub fn host(&self, name: &Name) -> Result<&Host> {
        self.hosts.get(name).ok_or_else(|| Error::UnknownHost {
            locket: self.name.clone(),
            host: name.clone(),
        })
    }

    /// Returns each secret of the locket a host may read: a module's own and a user's own.
    #[must_use]
    pub fn secrets(&self) -> &[Secret] {
        &self.secrets
    }

    /// Returns the locket's directory, less what its ignore files exclude, as it was read.
    #[must_use]
    pub fn directory(&self) -> &FileSystemObject {
        &self.directory
    }

    /// Returns `accounts/`, which the locket's chain shares.
    #[must_use]
    pub fn accounts(&self) -> Accounts {
        Accounts::new(&self.top, &self.directory)
    }

    /// Mints the credential `host` boots with, under `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] if `root` is not the key the locket was opened under.
    pub fn credential(&self, root: &Seed<Root>, host: &Host) -> Result<Credential<identity::Host>> {
        self.pinned.verify(&root.child(&self.name))?;
        let names = Names {
            locket: self.name.clone(),
            host: host.name.clone(),
        };
        Ok(Credential::new(root, names, self.pinned.relay.clone()))
    }
}
