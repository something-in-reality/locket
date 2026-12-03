//! [`Locket`], a locket resolved onto every host.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use identity::{Credential, Id, Name, Names, Root, Sealed, Seed};
use nix::{FileSystemObject, FlakeRef};
use protocol::Topology;
use protocol::process::RekeyedSecret;
use zeroize::Zeroizing;

use provision::{Provider, google_cloud};
use url::Url;

use crate::accounts;
use crate::app::{self, App, AppName};
use crate::error::{Error, Result};
use crate::file;
use crate::host::{Class, Host, Machine};
use crate::manifest::Manifest;
use crate::membership::{Membership, Pinned};
use crate::secret::{self, Secret};
use crate::tree::Imports;

/// A locket, resolved onto every host, with the directory it sits in.
///
/// A `Locket` exists only if the locket's file parses, its tree walks and every host composes.
/// Each [`Host`] holds what it composes, and every secret of the locket rekeyed under the host's
/// seed, of which its configuration names those it opens. A darwin host
/// may hold `log` and `object` but not `builder`. The log's seed is sealed to the host that holds
/// `log`.
///
/// # Examples
///
/// ```no_run
/// use identity::{Root, Seed};
/// use declaration::Locket;
///
/// let root = Seed::<Root>::read("root.seed")?;
/// let declaration = Locket::open("infrastructure/locket.toml", &root)?;
/// for host in declaration.hosts() {
///     println!("{} ({}): {} files", host.name(), host.platform(), host.files().len());
/// }
/// # Ok::<(), declaration::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locket {
    name: Name,
    file: PathBuf,
    locket: Pinned,
    nixpkgs: FlakeRef,
    nix_darwin: Option<FlakeRef>,
    topology: Topology,
    modules: Vec<String>,
    hosts: BTreeMap<Name, Host>,
    gateway: Option<Name>,
    bucket: Option<String>,
    apps: BTreeMap<AppName, App>,
    secrets: Vec<Secret>,
    log: Sealed,
    directory: FileSystemObject,
}

impl Locket {
    /// Reads the locket at `path`, `locket.toml` or `chain/<name>.toml`, and its directory, and
    /// resolves every host under `root`.
    ///
    /// Every id derives from `root` and the declaration. Each secret a host may read
    /// ([`Readable`](crate::Readable)) is opened under `root` and sealed under the host's seed; sealing is deterministic, so an unchanged secret
    /// seals to unchanged bytes.
    ///
    /// # Errors
    ///
    /// - [`Error::Io`] or [`Error::Ignore`] if a file cannot be read.
    /// - [`Error::Toml`] if the locket's file breaks its grammar.
    /// - [`Error::Declared`] if the declaration does not resolve: the path is not a locket's, a
    ///   relation fails, an import does not walk, a host does not compose, or a secret does not
    ///   open under `root`.
    pub fn open(path: impl AsRef<Path>, root: &Seed<Root>) -> Result<Locket> {
        Manifest::open(path)?.resolve(root)
    }

    /// Returns the locket `manifest` declares, pinned as `lock`, with every host resolved from
    /// the walked `imports` under `root`.
    fn new(manifest: Manifest, root: &Seed<Root>, imports: &Imports) -> Result<Self> {
        let locket = root.child(&manifest.name);
        let secrets = secret::secrets(&manifest.directory)?;
        let apps = app::apps(&manifest.directory)?;
        served(
            &apps,
            &accounts::declared(&manifest.directory, Provider::Cloudflare),
        )?;
        let mut plaintexts: BTreeMap<String, Zeroizing<Vec<u8>>> = BTreeMap::new();
        let hosts = manifest.hosts(imports, &secrets, &apps, |host, source, associated_data| {
            if !plaintexts.contains_key(source) {
                let opened = source.parse::<Secret>()?.open(root, &manifest.directory)?;
                plaintexts.insert(source.to_owned(), opened);
            }
            let seed = locket.child(host);
            Ok(RekeyedSecret {
                sealed: seed.seal(&associated_data.map(str::as_bytes), &plaintexts[source]),
                associated_data: associated_data.map(str::to_owned),
            })
        })?;
        let document = &manifest.document;
        let gateway = document.roles.gateway.first().cloned();
        if gateway.is_none() {
            needs_no_gateway(&hosts, &apps)?;
        }
        handed(&hosts, &apps)?;
        let ids = document
            .hosts
            .keys()
            .map(|name| (name.clone(), locket.child(name).id()))
            .collect();
        let declared = &document.locket;
        let pinned = Pinned::derive(&locket, declared.relay.clone());
        let modules = manifest
            .modules()
            .flat_map(|import| imports[import].modules.iter().cloned())
            .collect();
        Ok(Locket {
            log: locket.seal_log(document.roles.topology.log()),
            nixpkgs: declared.nixpkgs.clone(),
            nix_darwin: declared.nix_darwin.clone(),
            topology: Topology::new(ids, document.roles.topology.clone())?,
            modules,
            name: manifest.name,
            file: manifest.file,
            locket: pinned,
            hosts,
            gateway,
            bucket: declared
                .bucket
                .as_ref()
                .map(|bucket| bucket.project.clone()),
            apps,
            secrets,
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

    /// Returns the locket's id.
    #[must_use]
    pub fn id(&self) -> Id<identity::Locket> {
        self.locket.id
    }

    /// Returns the [`Membership`](crate::Membership) each of the locket's hosts holds.
    #[must_use]
    pub fn membership(&self) -> Membership {
        Membership::new(self.name.clone(), self.locket.clone())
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
    /// `locket` module states what the locket holds beside its hosts.
    #[must_use]
    pub fn modules(&self) -> &[String] {
        &self.modules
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

    /// Returns each app of `apps/`, by name, whether or not a host runs it.
    #[must_use]
    pub fn apps(&self) -> &BTreeMap<AppName, App> {
        &self.apps
    }

    /// Returns the host that holds `gateway`, if one does.
    #[must_use]
    pub fn gateway(&self) -> Option<&Host> {
        self.gateway.as_ref().map(|name| &self.hosts[name])
    }

    /// Returns the bucket that backs the blob store of `host`: on a store host running in the
    /// project of `[locket] bucket`, `gs://<bucket>`, the bucket of the locket in that project
    /// ([`google_cloud::bucket()`]); `None` on any other host, and on every host of a locket that
    /// declares no bucket.
    #[must_use]
    pub fn bucket(&self, host: &Host) -> Option<Url> {
        let Machine::Cloud(cloud) = host.machine() else {
            return None;
        };
        if self.bucket.as_deref() != Some(cloud.project()) {
            return None;
        }
        let mut store = self.topology.roles().store();
        if !store.any(|name| name == host.name()) {
            return None;
        }
        let bucket = google_cloud::bucket(cloud.project(), self.name.as_str());
        let url = Url::parse(&format!("gs://{bucket}"));
        Some(url.expect("a bucket's name, of a project and a locket, is a URL's host"))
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

    /// Returns the locket's topology: each host's name and id, and the hosts of each role.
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
        self.locket.verify(&root.child(&self.name))?;
        let names = Names {
            locket: self.name.clone(),
            host: host.name.clone(),
        };
        Ok(Credential::new(root, names, self.locket.relay.clone()))
    }
}

/// Refuses an app of `apps` whose domain no zone of `zones`, the stems of
/// `accounts/cloudflare/`, holds.
fn served(apps: &BTreeMap<AppName, App>, zones: &std::collections::BTreeSet<String>) -> Result<()> {
    for (name, app) in apps {
        let Some(domain) = app.domain() else {
            continue;
        };
        if !zones.iter().any(|zone| domain.within(zone)) {
            return Err(Error::declared_with_help(
                format!("unknown zone of domain `{domain}` of app `{name}`"),
                format!(
                    "declare the zone that holds it as `{}/{}/<zone>.toml`",
                    provision::ACCOUNTS,
                    Provider::Cloudflare
                ),
            ));
        }
    }
    Ok(())
}

/// Refuses a host of `hosts` that runs an app of `apps` stating a `domain`, in a locket with no
/// `gateway`, naming the role.
fn needs_no_gateway(hosts: &BTreeMap<Name, Host>, apps: &BTreeMap<AppName, App>) -> Result<()> {
    for host in hosts.values() {
        let mut served = host.apps().iter();
        let Some((app, domain)) = served.find_map(|app| Some((app, apps.get(app)?.domain()?)))
        else {
            continue;
        };
        let host = host.name();
        let role = crate::Role::Gateway;
        return Err(Error::declared_with_help(
            format!("missing role `{role}` for domain `{domain}` of app `{app}` on host `{host}`"),
            format!("`{role}` {}", role.definition()),
        ));
    }
    Ok(())
}

/// Refuses an input of an app of `apps` that names no app of `apps`, naming the file to write,
/// and an app with inputs more than one host of `hosts` runs, since each would hand it every
/// record and commit its outputs.
fn handed(hosts: &BTreeMap<Name, Host>, apps: &BTreeMap<AppName, App>) -> Result<()> {
    for (name, app) in apps {
        if let Some(input) = app
            .inputs()
            .iter()
            .find(|input| !apps.contains_key(input.app()))
        {
            return Err(Error::declared_with_help(
                format!("unknown app of input `{input}` of app `{name}`"),
                format!("write `{}`", input.app().path().display()),
            ));
        }
        if app.inputs().is_empty() {
            continue;
        }
        let mut runs = hosts.values().filter(|host| host.apps().contains(name));
        if let (Some(_), Some(second)) = (runs.next(), runs.next()) {
            return Err(Error::declared_with_help(
                format!(
                    "second host `{}` of app `{name}` with inputs",
                    second.name()
                ),
                "an app's records are handed on one host: running it on several, each to hand \
                 them in turn, needs a conditional commit on the app's position, which is not \
                 built",
            ));
        }
    }
    Ok(())
}

impl Manifest {
    /// Resolves every host under `root`, as [`Locket::open`] describes.
    pub(crate) fn resolve(self, root: &Seed<Root>) -> Result<Locket> {
        let imports = self.walk()?;
        Locket::new(self, root, &imports)
    }

    /// Resolves every host from the walked `imports`, with each of `secrets` it may read
    /// ([`secret::readable`]) rekeyed for it by `rekey`, given its source and where the host
    /// places it.
    fn hosts(
        &self,
        imports: &Imports,
        secrets: &[Secret],
        apps: &BTreeMap<AppName, App>,
        mut rekey: impl FnMut(&Name, &str, [&str; 2]) -> Result<RekeyedSecret>,
    ) -> Result<BTreeMap<Name, Host>> {
        let document = &self.document;
        let projects = accounts::projects(&self.directory);
        let resolved = document.hosts.iter().map(|(name, declared)| {
            let platform = document.platform(name);
            let files = file::files(name, declared, imports)?;
            let modules = declared
                .imports()
                .flat_map(|import| imports[import].modules.iter().cloned())
                .collect();
            let secrets = secret::readable(name, secrets, declared.imports())?.try_map(
                |secret, placement| {
                    let source = secret.to_string();
                    rekey(name, &source, [&source, &placement])
                },
            )?;
            if let Some(app) = declared.apps.iter().find(|app| !apps.contains_key(*app)) {
                return Err(Error::declared_with_help(
                    format!("unknown app `{app}` of host `{name}`"),
                    format!("write `{}`", app.path().display()),
                ));
            }
            let host = Host {
                name: name.clone(),
                platform,
                modules,
                users: declared.users.clone(),
                apps: declared.apps.clone(),
                files,
                secrets,
                state_version: document.locket.state_version.of(Class::from(platform)),
                machine: document.machine(name, &projects)?,
            };
            Ok((name.clone(), host))
        });
        resolved.collect()
    }
}
