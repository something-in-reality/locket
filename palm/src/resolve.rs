//! The reader: walk the repo, validate the declaration, render it into the
//! lock. Pure but for `Resolved::commit`, the write it owns. The
//! pins are the caller's — `apply` resolves them, `check` re-derives what it
//! can — so resolution itself is seedless and networkless.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use protocol::Layout;
use protocol::lock::{
    AppServices, BuilderService, Host, Image, Lock, NixpkgsPin, ObjectService, ServiceHosts,
    Services, TreePin,
};

use crate::manifest::{Manifest, NixosHost, RootName};
use crate::tree;

/// The resolutions resolution itself cannot perform, supplied by the caller.
/// Each is a fact about something outside the working tree — a branch's
/// current revision, an image's bytes — so keeping them here is what leaves
/// `resolve` seedless, networkless and diskless. `apply` resolves them
/// afresh; `check` and `update` carry the committed lock's forward, which is
/// what makes re-authoring byte-exact.
#[derive(Debug, Clone)]
pub struct Pins {
    pub nixpkgs: NixpkgsPin,
    pub tree: TreePin,
    /// Each cloud host's image, by host name. A host with no entry has never
    /// had a disk built for it.
    pub images: BTreeMap<String, Image>,
}

#[derive(Debug)]
pub struct Resolved {
    pub lock: Lock,
    /// The manifest the lock was read from, retained for renders that act on
    /// declarations directly (cloud placement).
    pub manifest: Manifest,
    /// The lock's committed JSON text; `changed` says whether it differs
    /// from the copy on disk.
    pub lock_json: String,
    pub path: PathBuf,
    pub changed: bool,
    pub root: PathBuf,
}

impl Resolved {
    /// The summary line printed after resolving.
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
    }

    /// Persist the lock: write `clusters/<c>/cluster.lock`.
    pub fn commit(&self) -> Result<()> {
        if !self.changed {
            return Ok(());
        }
        fs::write(&self.path, &self.lock_json)
            .with_context(|| format!("writing {}", self.path.display()))
    }
}

/// Render the cluster at `cluster` into its lock, under the given pins.
pub fn resolve(cluster: &Path, pins: Pins) -> Result<Resolved> {
    let (root, name) = locate(cluster)?;
    let manifest_path = root.join("clusters").join(&name).join("cluster.toml");
    let text = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = Manifest::parse(&text)?;

    let Pins {
        nixpkgs,
        tree: tree_pin,
        mut images,
    } = pins;
    let mut hosts = BTreeMap::new();
    for (host, decl) in &manifest.nixos.hosts {
        hosts.insert(
            host.as_str().to_string(),
            resolve_host(&root, host.as_str(), decl, images.remove(host.as_str()))?,
        );
    }
    // [embedded.hosts] is reserved: validated by the parse, acted on by
    // nothing — an embedded host composes no closure.

    let names = |hosts: &[crate::manifest::HostName]| -> Vec<String> {
        hosts.iter().map(|h| h.as_str().to_string()).collect()
    };
    let services = &manifest.cluster.services;
    let lock = Lock {
        cluster: name.clone(),
        repo: manifest.cluster.repo.clone(),
        nixpkgs,
        tree: tree_pin,
        layout: Layout::declared(),
        services: Services {
            log: services.log.as_ref().map(|s| ServiceHosts {
                hosts: names(&s.hosts),
            }),
            object: services.object.as_ref().map(|s| ObjectService {
                hosts: names(&s.hosts),
                grace_days: s.grace_days,
            }),
            builder: services.builder.as_ref().map(|s| BuilderService {
                hosts: names(&s.hosts),
                jobs: s.jobs,
                cores: s.cores,
            }),
        },
        app_services: AppServices {
            database: manifest
                .cluster
                .app_services
                .database
                .as_ref()
                .map(|s| ServiceHosts {
                    hosts: names(&s.hosts),
                }),
        },
        hosts,
    };

    // The cloud placements, read by the provider whose fields they are
    // written in. Resolution is where both entry points meet, so the reading
    // `apply` plans a machine from is the reading `check` refuses a typo by.
    crate::cloud::validate(&lock)?;

    let lock_json = lock.to_json()?;
    let path = root.join("clusters").join(&name).join("cluster.lock");
    let changed = fs::read_to_string(&path)
        .map(|old| old != lock_json)
        .unwrap_or(true);
    Ok(Resolved {
        lock,
        manifest,
        lock_json,
        path,
        changed,
        root,
    })
}

fn resolve_host(root: &Path, host: &str, decl: &NixosHost, image: Option<Image>) -> Result<Host> {
    let list = |names: &[RootName]| -> Vec<String> {
        names.iter().map(|n| n.as_str().to_string()).collect()
    };
    let users = list(&decl.users);
    // A `home/` tree outside `users/` is placed for each non-root user.
    let non_root: Vec<String> = users.iter().filter(|u| *u != "root").cloned().collect();

    let mut files = Vec::new();
    for (kind, selections) in [
        ("features", &decl.features),
        ("settings", &decl.settings),
        ("users", &decl.users),
    ] {
        for name in selections {
            files.extend(
                tree::placed_files(root, kind, name.as_str(), &non_root)
                    .with_context(|| format!("host `{host}`"))?,
            );
        }
    }
    let mut seen = std::collections::BTreeMap::new();
    for file in &files {
        if let Some(other) = seen.insert(file.dst.as_str(), file.src.as_str()) {
            bail!(
                "host `{host}`: `{}` is placed twice, by {other} and {}; a destination takes \
                 one source — drop one of the two selections in cluster.toml",
                file.dst,
                file.src
            );
        }
    }

    Ok(Host {
        system: decl.architecture.linux_double().to_string(),
        placement: decl.placement.clone(),
        image,
        features: list(&decl.features),
        settings: list(&decl.settings),
        users,
        files,
    })
}

/// A cluster is `clusters/<name>/` inside its data repo — one path names the
/// cluster and locates the repo root.
pub fn locate(cluster: &Path) -> Result<(PathBuf, String)> {
    let dir = cluster
        .canonicalize()
        .with_context(|| format!("resolving {}", cluster.display()))?;
    if !dir.join("cluster.toml").is_file() {
        bail!(
            "{} holds no cluster.toml; every verb takes a cluster directory — pass \
             --cluster <repo>/clusters/<name>",
            dir.display()
        );
    }
    let name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .ok_or_else(|| {
            anyhow!(
                "{} has no final path component to name the cluster — pass \
                 --cluster <repo>/clusters/<name>",
                dir.display()
            )
        })?;
    let root = match (
        dir.parent().and_then(Path::file_name),
        dir.parent().and_then(Path::parent),
    ) {
        (Some(c), Some(root)) if c == "clusters" => root.to_path_buf(),
        _ => bail!(
            "{} does not sit under clusters/; a cluster is <repo>/clusters/<name> — pass a \
             directory inside the data repo",
            dir.display()
        ),
    };
    Ok((root, name))
}
