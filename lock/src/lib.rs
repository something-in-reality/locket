//! lock: `clusters/<c>/cluster.lock`, TOML and strict. It holds a declaration,
//! its resolutions, and what its tree walks to. Every verb takes a
//! [`Cluster`]: authoring mints the identity cards from a
//! `Seed<identity::Cluster>` and calls [`Lock::build`], and
//! [`Cluster::lock`] lifts the resolutions from the committed lock, builds
//! again and compares by `Eq`. Those are the two public paths to a `Lock`, so
//! one in hand is authored or proven. That proof is correctness against the
//! tree: the seed backs only what [`Resolutions::derive`] mints, and git with
//! content addressing is what holds a revision to its bytes.
//! [`Selection`] carries the modules nix imports, the packages it resolves by
//! name and the files it places, so nix reads an [`Input`] and walks nothing. A
//! [`Remote`] reaches the same clusters over a git url. This crate is the
//! workspace's one reader of `cluster.toml`, and no type it exports names one.
//!
//! # Examples
//!
//! Opening a cluster, verifying its committed lock and rendering one host's
//! build input:
//!
//! ```no_run
//! use std::path::Path;
//!
//! use lock::Cluster;
//!
//! let cluster = Cluster::open(Path::new("/repo/clusters/dev"))?;
//! let lock = cluster.lock()?;
//! for (name, _) in lock.hosts() {
//!     let input = lock.to_input(name)?;
//!     println!("{name}: {} bytes of build input", input.len());
//! }
//! # Ok::<(), lock::Error>(())
//! ```

mod cluster;
mod error;
mod hash;
mod host;
mod manifest;
mod remote;
mod resolutions;
mod secret;
mod selection;
mod service;
pub mod spec;
mod tree;

use std::collections::BTreeMap;
use std::fmt;

use identity::{EndpointId, Name};
use serde::{Deserialize, Serialize};

pub use cluster::Cluster;
pub use error::{Error, Result};
use host::Selects;
pub use host::{Host, Location, Provider, UserName};
pub use remote::Remote;
pub use resolutions::{Belmont, Identity, Nixpkgs, Pins, Resolutions};
pub use secret::{SECRET, Secret};
use selection::Selections;
pub use selection::{Destination, Placement, Selection};
pub use service::{Builder, Object, Service, ServiceHosts, Services, Topology};
pub use spec::{Input, Spec};
pub use tree::{Root, RootName};

/// The grammar this belmont authors and reads. A lock declaring another
/// version is refused, naming both.
pub const VERSION: u32 = 1;

/// The whole lock. A key this grammar does not name is drift or a hand edit,
/// and the parse refuses both.
///
/// Parsing and rendering are deliberately asymmetric. `Deserialize` is
/// withheld, so a document reaches a `Lock` only through the validating parse
/// behind [`Lock::build`] and [`Cluster::lock`]:
///
/// ```compile_fail,E0277
/// fn deserializes<T: for<'de> serde::Deserialize<'de>>() {}
/// deserializes::<lock::Lock>();
/// ```
///
/// `Serialize` is withheld for the same reason in reverse: the committed
/// rendering is a stable, human-diffable document with its own key order and
/// column alignment, which serde's data model does not express, so
/// [`Lock::render`] writes it and is the one rendering there is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    version: u32,
    /// The data repo's git url, verbatim from `[cluster] repo`, where the
    /// builder fetches the revisions it publishes as `Head`.
    ///
    /// The declaration states it and the lock carries it.
    repo: String,
    belmont: Belmont,
    nixpkgs: Nixpkgs,
    identity: Identity,
    features: BTreeMap<RootName, Selection>,
    settings: BTreeMap<RootName, Selection>,
    users: BTreeMap<RootName, Selection>,
    services: Services,
    hosts: BTreeMap<Name, Host>,
    secrets: Vec<Secret>,
}

/// The lock as serde reads it: [`Lock`]'s field list, mirrored, so
/// deserialization lands in [`Lock::parse`] and nowhere else.
///
/// The mirror is held to the remote type field for field, and drift either way
/// is a compile error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, remote = "Lock")]
struct Document {
    version: u32,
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
    /// Builds `cluster`'s lock under `resolutions`.
    ///
    /// The tree decides everything the resolutions do not, so two builds of one
    /// tree are one lock.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when the declaration, the resolutions and the tree
    /// do not answer for one another, and [`Error::Io`] when the tree does not
    /// read.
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
                let identity = cards.get(name).copied().ok_or_else(|| {
                    Error::declared(format!(
                        "expected an identity card for host `{name}` in cluster `{}`, found \
                         none",
                        cluster.name()
                    ))
                })?;
                Ok((
                    name.clone(),
                    Host {
                        location: declared.location.clone(),
                        system: declared.architecture.linux_system().to_string(),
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

    /// Parses a committed lock, through the grammar's one deserialization and
    /// the validation behind it.
    ///
    /// Interior to the crate: the public paths to a [`Lock`] are
    /// [`Lock::build`] and [`Cluster::lock`], so one in hand is authored
    /// or proven.
    pub(crate) fn parse(path: &std::path::Path, text: &str) -> Result<Self> {
        let lock = toml::Deserializer::parse(text)
            .and_then(Document::deserialize)
            .map_err(|source| Error::Toml {
                path: path.to_owned(),
                source,
            })?;
        lock.validate()?;
        Ok(lock)
    }

    /// Returns the resolutions this lock holds, which is what a build without
    /// a seed re-authors under.
    #[must_use]
    pub fn to_resolutions(&self) -> Resolutions {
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

    /// Returns the hosts the lock states, by name.
    #[must_use]
    pub fn hosts(&self) -> &BTreeMap<Name, Host> {
        &self.hosts
    }

    /// Returns the data repo's git url, as the declaration wrote it.
    #[must_use]
    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// Returns the services the cluster runs, and where.
    #[must_use]
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// Returns the sealed files the cluster places.
    #[must_use]
    pub fn secrets(&self) -> &[Secret] {
        &self.secrets
    }

    /// Returns the belmont that authored the lock.
    #[must_use]
    pub fn belmont(&self) -> &Belmont {
        &self.belmont
    }

    /// Returns the locked nixpkgs.
    #[must_use]
    pub fn nixpkgs(&self) -> &Nixpkgs {
        &self.nixpkgs
    }

    /// Returns the cluster's card.
    #[must_use]
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// Returns one root's selections, as the walk found them.
    #[must_use]
    pub fn selections(&self, root: Root) -> &BTreeMap<RootName, Selection> {
        match root {
            Root::Features => &self.features,
            Root::Settings => &self.settings,
            Root::Users => &self.users,
        }
    }

    /// Returns the cluster's membership: every host's endpoint id, from the
    /// cards.
    ///
    /// The lock is the declaration, so the hosts it holds are the whole
    /// cluster. A host's mesh endpoint admits an accepted connection exactly
    /// when this list names its peer.
    #[must_use]
    pub fn members(&self) -> Vec<EndpointId> {
        self.hosts.values().map(|host| host.identity).collect()
    }

    /// Returns where the cluster's services are, from the cards: the endpoint
    /// a host dials for the log.
    #[must_use]
    pub fn to_topology(&self) -> Topology {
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

    /// Holds the relations the grammar cannot state.
    ///
    /// A service names a host the lock holds, `sealed` covers a secret's
    /// audience exactly, a selection a host names is walked, and every host
    /// composes.
    ///
    /// The seals are held before the compositions, because a composition
    /// reads a placement's seal: a lock whose seals cover their audiences
    /// answers for every sealed placement it holds, so that refusal is the one
    /// an operator sees.
    fn validate(&self) -> Result<()> {
        if self.version != VERSION {
            return Err(Error::declared(format!(
                "expected cluster.lock version {VERSION}, found version {}",
                self.version
            )));
        }
        for secret in &self.secrets {
            if !secret.sealed.keys().eq(&secret.audience) {
                return Err(Error::declared(format!(
                    "expected `{}` sealed for [{}], found [{}]",
                    secret.src,
                    names(&secret.audience),
                    names(secret.sealed.keys())
                )));
            }
        }
        for (service, hosts) in self.services.declared() {
            for host in hosts {
                if !self.hosts.contains_key(host.as_str()) {
                    return Err(Error::declared(format!(
                        "the lock places service `{service}` on `{host}` and names no such host"
                    )));
                }
            }
        }
        for (name, host) in &self.hosts {
            for selected in host.selected() {
                let (root, selection) = (selected.root, selected.name);
                if !self.selections(root).contains_key(selection.as_str()) {
                    return Err(Error::declared(format!(
                        "host `{name}` selects `{selection}` and the lock holds no {root} of \
                         that name"
                    )));
                }
            }
            // A lock that cannot be composed is not one: the placements every
            // host resolves are what hold a destination to one source, and a
            // sealed one to the blob its ciphertext is committed under.
            self.placed(name, host)?;
        }
        Ok(())
    }
}

/// Walks every selection the cluster's hosts name, once.
///
/// A selection is walked under the first host that names it, which is the host
/// a refusal reports against.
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
            let selection = tree::selection(cluster.repo(), host, root, &name)?;
            walked.entry(root).or_default().insert(name, selection);
            Ok(walked)
        })
}

impl Lock {
    /// Returns the committed rendering: values first, then a table per
    /// selection, per service and per host, in the grammar's own order.
    ///
    /// Stable in the lock's own ordering, so a diff is what changed. The one
    /// rendering there is, and fallible because a TOML value serializer is:
    /// `Display` cannot carry what a refusal here says.
    ///
    /// # Errors
    ///
    /// [`Error::Render`] when a value does not render as a TOML value.
    pub fn render(&self) -> Result<String> {
        let mut out = String::new();
        for (key, rendered) in [
            ("version", value(&self.version)?),
            ("repo", value(&self.repo)?),
            ("belmont", value(&self.belmont)?),
            ("nixpkgs", value(&self.nixpkgs)?),
        ] {
            row(&mut out, 0, key, &rendered);
        }
        table(&mut out, "identity");
        row(&mut out, 0, "cluster", &value(&self.identity.cluster)?);

        for root in Root::ALL {
            for (name, selection) in self.selections(root) {
                const WIDTH: usize = "packages".len();
                table(&mut out, &format!("{root}.{name}"));
                row(&mut out, WIDTH, "hash", &value(&selection.hash)?);
                for (key, list) in [
                    ("modules", &selection.modules),
                    ("packages", &selection.packages),
                ] {
                    if !list.is_empty() {
                        row(&mut out, WIDTH, key, &value(list)?);
                    }
                }
                if !selection.files.is_empty() {
                    let mut files = String::from("[\n");
                    for file in &selection.files {
                        files.push_str("  ");
                        files.push_str(&value(file)?);
                        files.push_str(",\n");
                    }
                    files.push(']');
                    row(&mut out, WIDTH, "files", &files);
                }
            }
        }

        if let Some(log) = &self.services.log {
            const WIDTH: usize = "hosts".len();
            table(&mut out, "services.log");
            row(&mut out, WIDTH, "hosts", &value(&log.hosts)?);
        }
        if let Some(object) = &self.services.object {
            const WIDTH: usize = "grace-days".len();
            table(&mut out, "services.object");
            row(&mut out, WIDTH, "hosts", &value(&object.hosts)?);
            row(&mut out, WIDTH, "grace-days", &value(&object.grace_days)?);
        }
        if let Some(builder) = &self.services.builder {
            const WIDTH: usize = "cores".len();
            table(&mut out, "services.builder");
            row(&mut out, WIDTH, "hosts", &value(&builder.hosts)?);
            row(&mut out, WIDTH, "jobs", &value(&builder.jobs)?);
            row(&mut out, WIDTH, "cores", &value(&builder.cores)?);
        }

        for (name, host) in &self.hosts {
            const WIDTH: usize = "location".len();
            table(&mut out, &format!("hosts.{name}"));
            row(&mut out, WIDTH, "location", &value(&host.location)?);
            row(&mut out, WIDTH, "system", &value(&host.system)?);
            for root in Root::ALL {
                let names: Vec<&RootName> = host.names(root).collect();
                if !names.is_empty() {
                    row(&mut out, WIDTH, root.as_str(), &value(&names)?);
                }
            }
            row(&mut out, WIDTH, "identity", &value(&host.identity)?);
        }

        for secret in &self.secrets {
            const WIDTH: usize = "audience".len();
            out.push_str("\n[[secrets]]\n");
            row(&mut out, WIDTH, "src", &value(&secret.src)?);
            row(&mut out, WIDTH, "audience", &value(&secret.audience)?);
            row(&mut out, WIDTH, "sealed", &value(&secret.sealed)?);
        }
        Ok(out)
    }
}

/// Returns names as a refusal lists them.
fn names<'a>(names: impl IntoIterator<Item = &'a Name>) -> String {
    names
        .into_iter()
        .map(Name::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Writes one row of a table, its key padded to the width the table renders
/// under.
///
/// The width of that table's longest key, so its values line up whatever a
/// record holds.
fn row(out: &mut String, width: usize, key: &str, rendered: &str) {
    use fmt::Write as _;

    // `fmt::Write` on a `String` never refuses.
    writeln!(out, "{key:<width$} = {rendered}").expect("a String takes every write");
}

/// Opens a table, preceded by the blank line the document separates tables
/// with.
fn table(out: &mut String, header: &str) {
    out.push_str("\n[");
    out.push_str(header);
    out.push_str("]\n");
}

/// Returns one TOML value, inline: the rendering the grammar is written in.
pub(crate) fn value<T: Serialize + ?Sized>(v: &T) -> Result<String> {
    let mut out = String::new();
    v.serialize(toml::ser::ValueSerializer::new(&mut out))?;
    Ok(out)
}
