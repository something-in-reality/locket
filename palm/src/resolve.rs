//! The one reader: walk the repo, validate the declarations, resolve the lock.
//! Pure but for `Resolved::commit`, the one write it owns.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::identity::{self, Seed};
use crate::lock::{Cache, File, Host, Lock, Persist, PersistKind, Pin, User};
use crate::manifest::{FeaturePath, HostName, Manifest, ManifestHost, Relay, Subpath};
use anyhow::{Context, Result, anyhow, bail};
use walkdir::WalkDir;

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
        // Derived credentials land under /var/lib/secrets and must outlive
        // tmpfs like any delivered secret.
        if [&manifest.cluster.cache, &manifest.cluster.builder]
            .iter()
            .any(|role| role.as_ref() == Some(host))
        {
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
                key: crate::cache::public_key(seed, &name)?,
            })
        })
        .transpose()?;

    let lock = Lock {
        cluster: name.clone(),
        log: manifest.cluster.log.clone(),
        cache,
        builder: manifest.cluster.builder.clone(),
        palm: manifest.cluster.palm.clone(),
        relay,
        // resolve is pure; the impure edge computes the pin after minting and
        // completes the lock before commit.
        pin: None,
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

/// Every declared feature — cluster features prepended to each host's — has a
/// directory under `features/`. Seedless, so `check` and a git hook can hold
/// the lock-clean invariant without deriving identities.
fn check_feature_dirs(root: &Path, manifest: &Manifest) -> Result<()> {
    for (host, decl) in &manifest.hosts {
        for f in manifest.cluster.features.iter().chain(&decl.features) {
            if !root.join("features").join(f.as_str()).is_dir() {
                bail!("host `{host}` declares feature `{f}` but features/{f}/ does not exist");
            }
        }
    }
    Ok(())
}

/// Seedless validation for the lock-clean invariant: the manifest parses and
/// validates, every declared feature dir exists, and the committed lock parses
/// as JSON and names exactly the manifest's hosts. Derived facts are palm's to
/// write, so the host set is the one drift a hook can catch without the seed.
pub fn check(cluster: &Path) -> Result<()> {
    let (root, name) = locate(cluster)?;
    let manifest_path = root.join("clusters").join(&name).join("cluster.toml");
    let text = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = Manifest::parse(&text)?;
    check_feature_dirs(&root, &manifest)?;

    let lock_path = root.join("clusters").join(&name).join("cluster.lock");
    let lock_text = fs::read_to_string(&lock_path)
        .with_context(|| format!("reading {}", lock_path.display()))?;
    let lock: serde_json::Value = serde_json::from_str(&lock_text)
        .with_context(|| format!("parsing {}", lock_path.display()))?;

    let lock_hosts: BTreeSet<&str> = lock["hosts"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .map(String::as_str)
        .collect();
    let manifest_hosts: BTreeSet<&str> = manifest.hosts.keys().map(HostName::as_str).collect();
    if lock_hosts != manifest_hosts {
        bail!("lock host set {lock_hosts:?} != manifest host set {manifest_hosts:?}");
    }
    Ok(())
}

fn resolve_host(
    seed: &Seed,
    root: &Path,
    cluster: &str,
    host: &str,
    decl: &ManifestHost,
    shared: &[FeaturePath],
    service_state: &[String],
) -> Result<Host> {
    // cluster features first, then this host's; palm injects no feature by name.
    let features: Vec<FeaturePath> = shared.iter().chain(decl.features.iter()).cloned().collect();

    let system = decl.system;
    let endpoint = identity::node_id(seed, cluster, host)?;

    let (modules, users) = enumerate_modules(root, &features)?;
    let files = place_files(root, &features, &users)?;

    let settings = match serde_json::to_value(&decl.settings)? {
        serde_json::Value::Object(map) => map,
        other => bail!("host `{host}`: settings serialized to {other:?}, expected an object"),
    };

    let declared: Vec<String> = decl.persist.iter().chain(service_state).cloned().collect();
    let persist = persist_set(host, &declared, &users, root, &features)?;

    Ok(Host {
        system,
        layout: decl.layout,
        persist,
        features,
        users,
        settings,
        endpoint,
        modules,
        files,
    })
}

/// What survives a reboot: the declared directories, then every delivered
/// secret's destination — derived, never declared, because a host that
/// forgets its secrets on reboot is broken by construction. Ownership is
/// derived too: a path under a declared user's home belongs to that user.
fn persist_set(
    host: &str,
    declared: &[String],
    users: &[User],
    root: &Path,
    features: &[FeaturePath],
) -> Result<Vec<Persist>> {
    let mut set = Vec::new();
    for path in declared {
        let (user, group, mode) = match path.strip_prefix("/home/") {
            Some(rest) => {
                let name = rest.split('/').next().unwrap_or_default();
                if !users.iter().any(|u| u.name == name) {
                    bail!(
                        "host `{host}`: persist path `{path}` names user `{name}`, \
                         which the host does not declare"
                    );
                }
                (name.to_string(), "users".to_string(), "0700".to_string())
            }
            None => ("root".to_string(), "root".to_string(), "0755".to_string()),
        };
        set.push(Persist {
            path: path.clone(),
            kind: PersistKind::Dir,
            user,
            group,
            mode,
        });
    }
    let humans: Vec<String> = users
        .iter()
        .map(|u| u.name.clone())
        .filter(|n| n != "root")
        .collect();
    for f in crate::secret::placements(root, features, &humans)? {
        // A secret already inside a persisted directory rides that mount.
        if set
            .iter()
            .any(|p| f.dst.starts_with(&format!("{}/", p.path)))
        {
            continue;
        }
        set.push(Persist {
            path: f.dst,
            kind: PersistKind::File,
            user: f.owner,
            group: f.group,
            mode: "0600".to_string(),
        });
    }
    Ok(set)
}

fn enumerate_modules(root: &Path, features: &[FeaturePath]) -> Result<(Vec<Subpath>, Vec<User>)> {
    let mut modules = Vec::new();
    let mut users = Vec::new();
    for f in features {
        let dir = root.join("features").join(f.as_str());
        let user_module = match f.as_str().strip_prefix("users/") {
            Some(user) => {
                let default_nix = dir.join("default.nix");
                if !default_nix.is_file() {
                    bail!("feature `{f}` declares no user (missing default.nix)");
                }
                users.push(User {
                    name: user.to_string(),
                    module: subpath(root, &default_nix)?,
                });
                Some(default_nix)
            }
            None => None,
        };
        for p in nix_modules(&dir)? {
            if user_module.as_deref() == Some(p.as_path()) {
                continue;
            }
            modules.push(subpath(root, &p)?);
        }
    }
    Ok((modules, users))
}

fn place_files(root: &Path, features: &[FeaturePath], users: &[User]) -> Result<Vec<File>> {
    let humans: Vec<String> = users
        .iter()
        .map(|u| u.name.clone())
        .filter(|n| n != "root")
        .collect();
    let mut out = Vec::new();
    for f in features {
        let unit = root.join("features").join(f.as_str());
        for p in walk(&unit)? {
            if p.extension().is_some_and(|x| x == "secret") {
                continue;
            }
            match tree_of(&unit, &p) {
                Some(("home", sub)) => {
                    let targets = match f.as_str().strip_prefix("users/") {
                        Some(user) => vec![user.to_string()],
                        None => humans.clone(),
                    };
                    for u in &targets {
                        out.push(placed_home(u, rel(root, &p)?, &sub));
                    }
                }
                Some(("root", sub)) => out.push(placed_root(rel(root, &p)?, &sub)),
                _ => {}
            }
        }
    }
    Ok(out)
}

pub fn placed_home(user: &str, src: String, sub: &str) -> File {
    let base = format!("/home/{user}");
    File {
        src,
        dst: format!("{base}/{sub}"),
        owner: user.to_string(),
        group: "users".to_string(),
        dirs: rel_ancestors(sub)
            .into_iter()
            .map(|d| format!("{base}/{d}"))
            .collect(),
    }
}

pub fn placed_root(src: String, sub: &str) -> File {
    File {
        src,
        dst: format!("/{sub}"),
        owner: "root".to_string(),
        group: "root".to_string(),
        dirs: rel_ancestors(sub)
            .into_iter()
            .skip(1) // the top-level dir (/etc, /run, …) pre-exists
            .map(|d| format!("/{d}"))
            .collect(),
    }
}

fn rel_ancestors(rel: &str) -> Vec<String> {
    let parts: Vec<&str> = rel.split('/').collect();
    let mut acc = String::new();
    let mut out = Vec::new();
    for part in &parts[..parts.len().saturating_sub(1)] {
        if acc.is_empty() {
            acc = part.to_string();
        } else {
            acc = format!("{acc}/{part}");
        }
        out.push(acc.clone());
    }
    out
}

fn nix_modules(dir: &Path) -> Result<Vec<PathBuf>> {
    Ok(walk(dir)?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "nix"))
        .filter(|p| tree_of(dir, p).is_none())
        .collect())
}

const TREES: [&str; 2] = ["home", "root"];

/// The placement tree `p` belongs to and its relative path within it; `None`
/// for non-placement files. Skips components before the tree, so features can
/// group modules (`git/home/`, `nix/root/`) without shadowing it.
pub fn tree_of(unit: &Path, p: &Path) -> Option<(&'static str, String)> {
    let rel = p.strip_prefix(unit).ok()?;
    let mut comps = rel.components();
    let tree = comps
        .by_ref()
        .find_map(|c| TREES.iter().copied().find(|&t| c.as_os_str() == t))?;
    Some((tree, comps.as_path().to_string_lossy().into_owned()))
}

/// Every file under a tree, in deterministic order (sorted per directory) — the
/// module and placement enumerations are built on it.
pub fn walk(dir: &Path) -> Result<Vec<PathBuf>> {
    WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| match e {
            Ok(e) if e.file_type().is_file() => Some(Ok(e.into_path())),
            Ok(_) => None,
            Err(e) => Some(Err(
                anyhow::Error::new(e).context(format!("walking {}", dir.display()))
            )),
        })
        .collect()
}

pub fn rel(root: &Path, p: &Path) -> Result<String> {
    Ok(p.strip_prefix(root)
        .with_context(|| format!("{} lies outside the repo", p.display()))?
        .to_string_lossy()
        .into_owned())
}

fn subpath(root: &Path, p: &Path) -> Result<Subpath> {
    Subpath::try_from(rel(root, p)?)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_of_reads_the_tree_and_subpath() {
        let unit = Path::new("/home/dyl/infra/features/dev/claude-code");
        let p = unit.join("home/.claude/CLAUDE.md");
        assert_eq!(
            tree_of(unit, &p),
            Some(("home", ".claude/CLAUDE.md".to_string()))
        );
    }

    #[test]
    fn tree_of_is_none_outside_any_tree() {
        let unit = Path::new("/home/dyl/infra/features/dev/zsh");
        assert!(tree_of(unit, &unit.join("default.nix")).is_none());
    }

    #[test]
    fn root_tree_reads_the_path_after_the_component() {
        let unit = Path::new("/home/dyl/infra/features/nix");
        let p = unit.join("root/run/secrets/nix-access-tokens.secret");
        assert_eq!(
            tree_of(unit, &p),
            Some(("root", "run/secrets/nix-access-tokens.secret".to_string()))
        );
    }

    #[test]
    fn a_tree_is_found_below_grouping_dirs() {
        let unit = Path::new("/r/features/dev");
        assert_eq!(
            tree_of(unit, &unit.join("git/home/.config/git/config")),
            Some(("home", ".config/git/config".to_string()))
        );
        assert_eq!(
            tree_of(unit, &unit.join("nix/root/run/secrets/x.secret")),
            Some(("root", "run/secrets/x.secret".to_string()))
        );
    }

    #[test]
    fn the_outermost_tree_wins() {
        let unit = Path::new("/r/features/dev");
        let p = unit.join("home/.config/root/keymap.json");
        assert_eq!(
            tree_of(unit, &p),
            Some(("home", ".config/root/keymap.json".to_string()))
        );
    }
}
