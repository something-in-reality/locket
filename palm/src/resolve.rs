//! The one reader: walk the repo, validate the declarations, resolve the lock.
//! Pure — `effects` applies what this returns.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::identity::{self, Seed};
use crate::lock::{File, Host, Lock, Pin, User};
use crate::manifest::{FeaturePath, Manifest, ManifestHost, Subpath};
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
}

pub fn resolve(seed: &Seed, cluster: Option<&str>, data: &Path) -> Result<Resolved> {
    let root = repo_root(data)?;
    let (name, manifest_path) = pick_cluster(&root, cluster)?;
    let text = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = Manifest::parse(&text)?;

    let mut hosts = BTreeMap::new();
    for (host, decl) in &manifest.hosts {
        hosts.insert(
            host.clone(),
            resolve_host(seed, &root, host.as_str(), decl, &manifest.cluster.baseline)?,
        );
    }

    // The cluster's relay URL, from whichever host declares the relay
    // feature; a malformed [relay] table errors here rather than vanishing.
    let relay_url = manifest
        .hosts
        .values()
        .find_map(|d| d.relay().transpose())
        .transpose()?
        .map(|r| format!("https://{}", r.domain));

    let lock = Lock {
        cluster: name.clone(),
        relay_url,
        // resolve is pure; the impure edge computes the pin after minting and
        // completes the lock before commit.
        pin: None,
        hosts,
    };

    let path = root.join("clusters").join(&name).join("lock");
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

fn resolve_host(
    seed: &Seed,
    root: &Path,
    host: &str,
    decl: &ManifestHost,
    baseline: &[FeaturePath],
) -> Result<Host> {
    // baseline first, then this host's features; palm injects no feature by name.
    let features: Vec<FeaturePath> = baseline
        .iter()
        .chain(decl.features.iter())
        .cloned()
        .collect();
    for f in &features {
        if !root.join("features").join(f.as_str()).is_dir() {
            bail!("host `{host}` declares feature `{f}` but features/{f}/ does not exist");
        }
    }

    let system = decl.system;
    let platform = decl.platform().with_context(|| format!("host `{host}`"))?;

    let endpoint = identity::node_id(seed, host)?;

    let (modules, users) = enumerate_modules(root, &features)?;
    let files = place_files(root, &features, &users)?;

    let settings = match serde_json::to_value(&decl.settings)? {
        serde_json::Value::Object(map) => map,
        other => bail!("host `{host}`: settings serialized to {other:?}, expected an object"),
    };

    Ok(Host {
        system,
        platform,
        features,
        users,
        settings,
        endpoint,
        modules,
        files,
    })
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

fn repo_root(data: &Path) -> Result<PathBuf> {
    let dir = data
        .canonicalize()
        .with_context(|| format!("resolving {}", data.display()))?;
    if !dir.join("clusters").is_dir() {
        bail!(
            "{} is not a cluster-data repo (no clusters/ directory)",
            dir.display()
        );
    }
    Ok(dir)
}

fn pick_cluster(root: &Path, name: Option<&str>) -> Result<(String, PathBuf)> {
    if let Some(n) = name {
        let p = root.join("clusters").join(n).join("cluster.toml");
        if !p.is_file() {
            bail!("no such cluster: {}", p.display());
        }
        return Ok((n.to_string(), p));
    }
    let clusters: Vec<_> = fs::read_dir(root.join("clusters"))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .context("reading clusters/")?
        .into_iter()
        .filter(|p| p.is_dir() && p.join("cluster.toml").is_file())
        .collect();
    match clusters.as_slice() {
        [one] => {
            let stem = one
                .file_name()
                .ok_or_else(|| anyhow!("{} has no name", one.display()))?
                .to_string_lossy()
                .into_owned();
            Ok((stem, one.join("cluster.toml")))
        }
        [] => bail!("clusters/ holds no cluster"),
        many => bail!(
            "clusters/ holds {} clusters — name one: {}",
            many.len(),
            many.iter()
                .filter_map(|p| p.file_name())
                .map(|s| s.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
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
