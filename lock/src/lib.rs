//! lock — `clusters/<c>/cluster.lock`, TOML and strict: a declaration, its
//! resolutions, and what its tree walks to. Every verb takes a [`Cluster`]:
//! authoring mints the identity cards from a `Seed<identity::Cluster>` and
//! calls [`Lock::build`], and verification lifts the resolutions from the
//! committed lock, builds again and compares by `Eq`. [`Selection`] carries
//! the modules nix imports, the packages it resolves by name and the files it
//! places, so nix reads a [`Spec`] and walks nothing. This crate is the
//! workspace's one reader of `cluster.toml`, and no type it exports names one.

mod cluster;
mod hash;
mod host;
mod manifest;
mod resolutions;
mod secret;
mod selection;
mod service;
pub mod spec;
mod tree;

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context, Result, bail};
use identity::{EndpointId, Name};
use serde::{Deserialize, Serialize};

pub use cluster::Cluster;
pub use hash::Hash;
use host::Selects;
pub use host::{Host, Location, Provider, UserName};
pub use resolutions::{Belmont, Identity, Nixpkgs, Pins, Resolutions};
pub use secret::{SECRET, Secret};
use selection::Selections;
pub use selection::{Destination, Placement, Selection};
pub use service::{Builder, Object, Service, ServiceHosts, Services, Topology};
pub use spec::Spec;
pub use tree::{Root, RootName};

/// The grammar this belmont authors and reads. A lock declaring another
/// version is refused, naming both.
pub const VERSION: u32 = 1;

/// The whole lock. A key this grammar does not name is drift or a hand edit,
/// and the parse refuses both.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    version: u32,
    /// The data repo's git url, verbatim from `[cluster] repo` — where the
    /// builder fetches BUILD revisions. The declaration states it and the lock
    /// carries it.
    repo: String,
    belmont: Belmont,
    nixpkgs: Nixpkgs,
    identity: Identity,
    #[serde(default)]
    features: BTreeMap<RootName, Selection>,
    #[serde(default)]
    settings: BTreeMap<RootName, Selection>,
    #[serde(default)]
    users: BTreeMap<RootName, Selection>,
    #[serde(default)]
    services: Services,
    hosts: BTreeMap<Name, Host>,
    #[serde(default)]
    secrets: Vec<Secret>,
}

impl Lock {
    /// Build `cluster`'s lock under `resolutions`. The tree decides everything
    /// the resolutions do not, so two builds of one tree are one lock.
    pub fn build(cluster: &Cluster, resolutions: Resolutions) -> Result<Self> {
        let manifest = cluster.manifest()?;
        let Resolutions {
            belmont,
            nixpkgs,
            identity,
            hosts: cards,
            sealed,
        } = resolutions;

        // `[nixos.hosts]` is the whole of what the lock states: `[embedded]` is
        // reserved, validated by the parse, and composes no closure.
        let hosts: BTreeMap<Name, Host> = manifest
            .nixos
            .hosts
            .iter()
            .map(|(name, declared)| {
                let identity = cards.get(name).copied().with_context(|| {
                    format!(
                        "cluster `{}` declares host `{name}` and holds no identity for it; the \
                         cards are minted from the cluster seed — re-author the lock with the \
                         seed, then re-run",
                        cluster.name()
                    )
                })?;
                Ok((
                    name.clone(),
                    Host {
                        location: declared.location.clone(),
                        system: declared.architecture.linux_double().to_string(),
                        features: declared.features.clone(),
                        settings: declared.settings.clone(),
                        users: declared.users.clone(),
                        identity,
                    },
                ))
            })
            .collect::<Result<_>>()?;

        let mut selections = walk(cluster, &hosts)?;
        let secrets = secret::carried(&hosts, &selections, &sealed);
        let lock = Lock {
            version: VERSION,
            repo: manifest.cluster.repo.clone(),
            belmont,
            nixpkgs,
            identity,
            features: selections.remove(&Root::Features).unwrap_or_default(),
            settings: selections.remove(&Root::Settings).unwrap_or_default(),
            users: selections.remove(&Root::Users).unwrap_or_default(),
            services: Services::from(&manifest.cluster.services),
            hosts,
            secrets,
        };
        lock.validate()?;
        Ok(lock)
    }

    /// Parse a committed lock.
    pub fn parse(text: &str) -> Result<Self> {
        let lock: Lock = toml::from_str(text).context("parsing the lock")?;
        lock.validate()?;
        Ok(lock)
    }

    /// The cluster's committed lock, verified: it parses, and it is the lock
    /// this declaration and this tree build under its own resolutions. The one
    /// verification there is — checking a working tree is this call, and so is
    /// the builder's reading of a fetched revision.
    pub fn verify(cluster: &Cluster) -> Result<Self> {
        let path = cluster.lock_path();
        let committed = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "reading {}; every verb reads the committed lock — author it, then re-run",
                path.display()
            )
        })?;
        let lock = Lock::parse(&committed).with_context(|| path.display().to_string())?;
        if Lock::build(cluster, lock.resolutions())? != lock {
            bail!(
                "{} is not the lock this declaration and tree author — re-author the lock, then \
                 re-run",
                path.display()
            );
        }
        // Presence, not content: opening a blob needs a seed, and verify has
        // none by design. The hashes address the bytes wherever they travel.
        for secret in &lock.secrets {
            for (host, hash) in &secret.sealed {
                let blob = cluster.secret_path(*hash);
                if !blob.is_file() {
                    bail!(
                        "the lock seals `{}` for `{host}` at {} and no blob is committed \
                         there — commit the blob, or re-author the lock with the seed, then \
                         re-run",
                        secret.src,
                        blob.display()
                    );
                }
            }
        }
        Ok(lock)
    }

    /// The resolutions this lock holds — what a build without a seed re-authors
    /// under.
    pub fn resolutions(&self) -> Resolutions {
        Resolutions {
            belmont: self.belmont.clone(),
            nixpkgs: self.nixpkgs.clone(),
            identity: self.identity.clone(),
            hosts: self
                .hosts
                .iter()
                .map(|(name, host)| (name.clone(), host.identity))
                .collect(),
            sealed: self
                .secrets
                .iter()
                .map(|secret| (secret.src.clone(), secret.sealed.clone()))
                .collect(),
        }
    }

    pub fn hosts(&self) -> &BTreeMap<Name, Host> {
        &self.hosts
    }

    /// The data repo's git url, as the declaration wrote it.
    pub fn repo(&self) -> &str {
        &self.repo
    }

    pub fn services(&self) -> &Services {
        &self.services
    }

    pub fn secrets(&self) -> &[Secret] {
        &self.secrets
    }

    pub fn belmont(&self) -> &Belmont {
        &self.belmont
    }

    pub fn nixpkgs(&self) -> &Nixpkgs {
        &self.nixpkgs
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// One root's selections, as the walk found them.
    pub fn selections(&self, root: Root) -> &BTreeMap<RootName, Selection> {
        match root {
            Root::Features => &self.features,
            Root::Settings => &self.settings,
            Root::Users => &self.users,
        }
    }

    /// Where the cluster's services are, from the cards: the endpoint a host
    /// dials for the log, and the ones a builder waits on for durability.
    pub fn topology(&self) -> Topology {
        let ids = |service| -> Vec<EndpointId> {
            self.services
                .hosts(service)
                .into_iter()
                .flatten()
                .filter_map(|host| self.hosts.get(host).map(|h| h.identity))
                .collect()
        };
        Topology {
            log: ids(Service::Log),
            object: ids(Service::Object),
        }
    }

    /// The relations the grammar cannot state: a service names a host the lock
    /// holds, a selection a host names is walked, `sealed` covers a secret's
    /// audience exactly, and every host composes.
    fn validate(&self) -> Result<()> {
        if self.version != VERSION {
            bail!(
                "cluster.lock declares version {}; this belmont authors version {VERSION} — \
                 re-author the lock in this grammar, then re-run",
                self.version
            );
        }
        for (service, hosts) in self.services.declared() {
            for host in hosts {
                if !self.hosts.contains_key(host.as_str()) {
                    bail!(
                        "the lock places service `{service}` on `{host}` and names no such \
                         host — re-author the lock, then re-run"
                    );
                }
            }
        }
        for (name, host) in &self.hosts {
            for selected in host.selected() {
                let (root, selection) = (selected.root, selected.name);
                if !self.selections(root).contains_key(selection.as_str()) {
                    bail!(
                        "host `{name}` selects `{selection}` and the lock holds no {root} of \
                         that name — re-author the lock, then re-run"
                    );
                }
            }
            // A lock that cannot be composed is not one: the placements every
            // host resolves are what hold a destination to one source.
            self.placed(name, host)?;
        }
        for secret in &self.secrets {
            if !secret.sealed.keys().eq(&secret.audience) {
                bail!(
                    "`{}` is sealed for [{}] and its audience is [{}]; a seal covers its \
                     audience exactly, and the audience is derived from placement — re-author \
                     the lock with the seed, then re-run",
                    secret.src,
                    names(secret.sealed.keys()),
                    names(&secret.audience)
                );
            }
        }
        Ok(())
    }
}

/// Every selection the cluster's hosts name, walked once. A selection is
/// walked under the first host that names it — the host a refusal reports
/// against.
fn walk(cluster: &Cluster, hosts: &BTreeMap<Name, Host>) -> Result<Selections> {
    hosts
        .iter()
        .flat_map(|(name, host)| {
            host.selected()
                .map(move |selected| ((selected.root, selected.name.clone()), name))
        })
        .fold(BTreeMap::new(), |mut selected, (key, host)| {
            selected.entry(key).or_insert(host);
            selected
        })
        .into_iter()
        .try_fold(Selections::new(), |mut walked, ((root, name), host)| {
            let selection = tree::selection(cluster.repo(), root, &name)
                .with_context(|| format!("host `{host}`"))?;
            walked.entry(root).or_default().insert(name, selection);
            Ok(walked)
        })
}

impl fmt::Display for Lock {
    /// The committed rendering: values first, then a table per selection, per
    /// service and per host, in the grammar's own order. Stable in the lock's
    /// own ordering, so a diff is what changed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (key, rendered) in [
            ("version", value(&self.version)?),
            ("repo", value(&self.repo)?),
            ("belmont", value(&self.belmont)?),
            ("nixpkgs", value(&self.nixpkgs)?),
        ] {
            writeln!(f, "{key} = {rendered}")?;
        }
        writeln!(f, "\n[identity]")?;
        writeln!(f, "cluster = {}", value(&self.identity.cluster)?)?;

        for root in Root::ALL {
            for (name, selection) in self.selections(root) {
                const WIDTH: usize = "packages".len();
                writeln!(f, "\n[{root}.{name}]")?;
                row(f, WIDTH, "hash", &value(&selection.hash)?)?;
                for (key, list) in [
                    ("modules", &selection.modules),
                    ("packages", &selection.packages),
                ] {
                    if !list.is_empty() {
                        row(f, WIDTH, key, &value(list)?)?;
                    }
                }
                if !selection.files.is_empty() {
                    let mut files = String::from("[\n");
                    for file in &selection.files {
                        files.push_str(&format!("  {},\n", value(file)?));
                    }
                    files.push(']');
                    row(f, WIDTH, "files", &files)?;
                }
            }
        }

        if let Some(log) = &self.services.log {
            const WIDTH: usize = "hosts".len();
            writeln!(f, "\n[services.log]")?;
            row(f, WIDTH, "hosts", &value(&log.hosts)?)?;
        }
        if let Some(object) = &self.services.object {
            const WIDTH: usize = "grace-days".len();
            writeln!(f, "\n[services.object]")?;
            row(f, WIDTH, "hosts", &value(&object.hosts)?)?;
            row(f, WIDTH, "grace-days", &value(&object.grace_days)?)?;
        }
        if let Some(builder) = &self.services.builder {
            const WIDTH: usize = "cores".len();
            writeln!(f, "\n[services.builder]")?;
            row(f, WIDTH, "hosts", &value(&builder.hosts)?)?;
            row(f, WIDTH, "jobs", &value(&builder.jobs)?)?;
            row(f, WIDTH, "cores", &value(&builder.cores)?)?;
        }

        for (name, host) in &self.hosts {
            const WIDTH: usize = "location".len();
            writeln!(f, "\n[hosts.{name}]")?;
            row(f, WIDTH, "location", &value(&host.location)?)?;
            row(f, WIDTH, "system", &value(&host.system)?)?;
            for root in Root::ALL {
                let names: Vec<&RootName> = host.names(root).collect();
                if !names.is_empty() {
                    row(f, WIDTH, root.as_str(), &value(&names)?)?;
                }
            }
            row(f, WIDTH, "identity", &value(&host.identity)?)?;
        }

        for secret in &self.secrets {
            const WIDTH: usize = "audience".len();
            writeln!(f, "\n[[secrets]]")?;
            row(f, WIDTH, "src", &value(&secret.src)?)?;
            row(f, WIDTH, "audience", &value(&secret.audience)?)?;
            row(f, WIDTH, "sealed", &value(&secret.sealed)?)?;
        }
        Ok(())
    }
}

/// Names as a refusal lists them.
fn names<'a>(names: impl IntoIterator<Item = &'a Name>) -> String {
    names
        .into_iter()
        .map(Name::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// One row of a table, its key padded to the width the table renders under —
/// the width of that table's widest key, so its values line up whatever a
/// record holds.
fn row(f: &mut fmt::Formatter<'_>, width: usize, key: &str, rendered: &str) -> fmt::Result {
    writeln!(f, "{key:<width$} = {rendered}")
}

/// One TOML value, inline — the rendering the grammar is written in. A value
/// the serializer refuses is a formatting failure, not a panic.
pub(crate) fn value<T: Serialize + ?Sized>(v: &T) -> Result<String, fmt::Error> {
    let mut out = String::new();
    v.serialize(toml::ser::ValueSerializer::new(&mut out))
        .map_err(|_| fmt::Error)?;
    Ok(out)
}
