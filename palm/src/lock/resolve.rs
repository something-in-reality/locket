//! The one reader: walk the repo, validate the declarations, resolve the lock.
//! Pure but for `Resolved::commit`, the one write it owns.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::Seed;
use crate::lock::manifest::{Builder, Manifest, Relay};
use crate::lock::{App, Cache, Lock, Pin};

mod check;
mod features;
mod host;
mod tree;

pub use check::check;
pub use features::{placed_home, placed_root};
pub use tree::{rel, tree_of, walk};

use check::check_feature_dirs;
use host::resolve_host;

pub struct Resolved {
    pub lock: Lock,
    /// The manifest the lock was read from, retained for renders that
    /// consume declarations directly (cloud resources).
    pub manifest: Manifest,
    pub rendered: String,
    pub path: PathBuf,
    pub changed: bool,
    pub root: PathBuf,
}

impl Resolved {
    /// The product line: what the cluster resolved to. A cluster naming no
    /// log host is legal and worth saying — no broker, no tunnels.
    pub fn report(&self) {
        println!(
            "cluster `{}`: {} hosts{} → {}",
            self.lock.cluster,
            self.lock.hosts.len(),
            if self.changed {
                ", regenerated"
            } else {
                ", unchanged"
            },
            self.path.display()
        );
        if self.lock.log.is_none() {
            println!(
                "cluster `{}` names no log host — no broker, no tunnels",
                self.lock.cluster
            );
        }
    }

    /// Set the feature-tree pin and re-render; the impure edge calls this after
    /// computing the content hash. resolve is pure — this is where the pin lands.
    pub fn set_pin(&mut self, pin: Pin) -> Result<()> {
        self.lock.pin = Some(pin);
        self.rendered = self.lock.to_json()?;
        self.changed = fs::read_to_string(&self.path)
            .map(|old| old != self.rendered)
            .unwrap_or(true);
        Ok(())
    }

    /// Persist the lock: write `clusters/<c>/cluster.lock`. Nix reads it
    /// through a content-addressed store path palm hands the build, never git.
    pub fn commit(&self) -> Result<()> {
        if !self.changed {
            return Ok(());
        }
        fs::write(&self.path, &self.rendered)
            .with_context(|| format!("writing {}", self.path.display()))
    }
}

pub fn resolve(seed: &Seed, cluster: &Path) -> Result<Resolved> {
    let (root, name) = locate(cluster)?;
    let manifest_path = root.join("clusters").join(&name).join("cluster.toml");
    let text = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = Manifest::parse(&text)?;
    check_feature_dirs(&root, &manifest)?;

    let mut hosts = BTreeMap::new();
    for (host, decl) in &manifest.hosts {
        // Cluster-service state joins the persist set, derived — a cluster
        // fact implies what must survive on its host.
        let mut service_state: Vec<String> = Vec::new();
        // Under /var/lib/private: the services run DynamicUser, and systemd
        // owns the /var/lib/<name> symlink into it — persisting the symlink's
        // target keeps the scheme intact on a tmpfs root.
        if manifest.cluster.log.as_ref() == Some(host) {
            service_state.push("/var/lib/private/012-log".into());
        }
        if manifest.cluster.cache.as_ref() == Some(host) {
            service_state.push("/var/lib/private/atticd".into());
        }
        // postgres is not DynamicUser, so its state sits at the plain
        // /var/lib/postgresql, persisted directly.
        if manifest
            .cluster
            .app_services
            .as_ref()
            .and_then(|s| s.database.as_ref())
            == Some(host)
        {
            service_state.push("/var/lib/postgresql".into());
        }
        // Derived credentials land under /var/lib/secrets and must outlive
        // tmpfs like any delivered secret.
        let is_cache = manifest.cluster.cache.as_ref() == Some(host);
        let is_builder = manifest.cluster.builder.as_ref().map(|b| b.host()) == Some(host);
        if is_cache || is_builder {
            service_state.push("/var/lib/secrets".into());
        }
        hosts.insert(
            host.clone(),
            resolve_host(
                seed,
                &root,
                &name,
                host.as_str(),
                decl,
                &manifest.cluster.features,
                &service_state,
            )?,
        );
    }

    let relay = manifest.cluster.relay.as_ref().map(|r| match r {
        Relay::Named(name) => name.clone(),
        Relay::Owned(decl) => format!("https://{}", decl.domain),
    });
    let cache = manifest
        .cluster
        .cache
        .clone()
        .map(|host| -> Result<_> {
            Ok(Cache {
                host,
                key: crate::converge::cache::public_key(seed, &name)?,
            })
        })
        .transpose()?;
    let object = manifest
        .cluster
        .app_services
        .as_ref()
        .and_then(|s| s.object.as_ref());

    let lock = Lock {
        cluster: name.clone(),
        log: manifest.cluster.log.clone(),
        // The operator reader exists exactly when a broker does — one principal,
        // declared from the seed's grammar, its password never leaving the seed.
        operator_log: manifest
            .cluster
            .log
            .as_ref()
            .map(|_| crate::seed::identity::OPERATOR_LOG_USER.to_string()),
        cache,
        database: manifest
            .cluster
            .app_services
            .as_ref()
            .and_then(|s| s.database.clone()),
        builder: manifest.cluster.builder.as_ref().map(Builder::decl),
        palm: manifest.cluster.palm.clone(),
        object_hosts: object.map(|o| o.hosts().to_vec()).unwrap_or_default(),
        object_grace_days: object.map(|o| o.grace_days()),
        deliver_key: Some(crate::seed::identity::deliver_key(seed, &name)?),
        relay,
        // resolve is pure; the impure edge computes the pin after minting and
        // completes the lock before commit.
        pin: None,
        apps: manifest
            .apps
            .iter()
            .map(|(name, a)| {
                (
                    name.clone(),
                    App {
                        source: a.source.clone(),
                        hosts: a.hosts.clone(),
                    },
                )
            })
            .collect(),
        hosts,
    };

    let path = root.join("clusters").join(&name).join("cluster.lock");
    let rendered = lock.to_json()?;
    let changed = fs::read_to_string(&path)
        .map(|old| old != rendered)
        .unwrap_or(true);

    Ok(Resolved {
        lock,
        manifest,
        rendered,
        path,
        changed,
        root,
    })
}

/// A cluster is `clusters/<name>/` inside its data repo — one path names the
/// cluster and locates the repo root.
pub(crate) fn locate(cluster: &Path) -> Result<(PathBuf, String)> {
    let dir = cluster
        .canonicalize()
        .with_context(|| format!("resolving {}", cluster.display()))?;
    if !dir.join("cluster.toml").is_file() {
        bail!("{} holds no cluster.toml", dir.display());
    }
    let name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("{} has no name", dir.display()))?;
    let root = match (
        dir.parent().and_then(Path::file_name),
        dir.parent().and_then(Path::parent),
    ) {
        (Some(c), Some(root)) if c == "clusters" => root.to_path_buf(),
        _ => bail!(
            "{} is not clusters/<name> inside a data repo",
            dir.display()
        ),
    };
    Ok((root, name))
}
