//! The one reader: walk the repo, validate the declarations, resolve the lock.
//!
//! This module is pure — it reads the repo and returns the resolved lock;
//! `effects` applies it. Validation happens here, against the declarations, so
//! evaluation downstream starts from a cluster already known to be coherent.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::{File, FeaturePath, Host, Lock, Manifest, Subpath, System, User};
use anyhow::{Context, Result, anyhow, bail};
use identity::Seed;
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
        let buildable = self.lock.hosts.values().filter(|h| h.is_buildable()).count();
        println!(
            "cluster `{}`: {} hosts ({} buildable, {} pending){} → {}",
            self.lock.cluster,
            self.lock.hosts.len(),
            buildable,
            self.lock.hosts.len() - buildable,
            if self.changed {
                ", regenerated"
            } else {
                ", unchanged"
            },
            self.path.display()
        );
    }

    /// Complete the lock with the feature-tree pin — computed by the impure
    /// edge after minting — re-rendering so the committed JSON carries it.
    /// resolve stays pure; this is where the pin lands.
    pub fn set_pin(&mut self, pin: crate::Pin) -> Result<()> {
        self.lock.pin = Some(pin);
        self.rendered = self.lock.to_json()?;
        self.changed = fs::read_to_string(&self.path)
            .map(|old| old != self.rendered)
            .unwrap_or(true);
        Ok(())
    }
}

pub fn resolve(seed: &Seed, cluster: Option<&str>, data: Option<&Path>) -> Result<Resolved> {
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

/// One host's complete projection: the cluster baseline prepended to the
/// host's declared features, every feature validated against the repo,
/// hardware report and identity read, every config module and home file
/// enumerated. Hardware is the host's own `hardware.nix` — palm models none
/// of it, so the resolver carries no boot facts.
fn resolve_host(
    seed: &Seed,
    root: &Path,
    host: &str,
    decl: &crate::ManifestHost,
    baseline: &[crate::FeaturePath],
) -> Result<Host> {
    let host_dir = root.join("hosts").join(host);

    // The complete feature list: the cluster baseline first (membership
    // defaults and the network organ, all declared as data in
    // `[cluster] baseline`), then this host's own features. The interpreter
    // receives this list verbatim; palm injects no feature by name.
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

    let report = facter_of(&host_dir).with_context(|| format!("host `{host}`"))?;
    let system = match report.as_ref() {
        Some(r) => {
            let double = r["system"]
                .as_str()
                .context("facter.json has no `system` field")
                .with_context(|| format!("host `{host}`"))?;
            Some(System::try_from(double.to_string()).with_context(|| format!("host `{host}`"))?)
        }
        None => None,
    };

    let endpoint = identity::node_id(seed, host)?;

    let (modules, users) = enumerate_modules(root, &features)?;
    let files = place_files(root, &features, &users)?;

    let settings = match serde_json::to_value(&decl.settings)? {
        serde_json::Value::Object(map) => map,
        other => bail!("host `{host}`: settings serialized to {other:?}, expected an object"),
    };

    Ok(Host {
        system,
        features,
        users,
        settings,
        endpoint,
        modules,
        files,
    })
}

/// A feature's modules and users in declared order. Every `.nix` outside a
/// placement tree is a config module, recorded as a subpath into the feature
/// tree; a `users/<name>` feature's `default.nix` is its user module instead.
/// compose imports the real `.nix` from the pin — no file is read here.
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

/// Placement: every file under a feature's `home/` or `root/` tree lands on
/// the host, the tree fixing both destination and owner. A `home/` file lands
/// under each consuming user's home, owned by that user; a `root/` file lands
/// at the absolute path from `/`, owned by root. Owner is never declared — it
/// is the tree. A `.secret` is skipped here: it is a deploy-time delivery,
/// never a committed store symlink.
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

/// A `home/` file: placed under the user's home, owned by that user; its
/// ancestor directories made absolute under that home.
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

/// A `root/` file: placed at the absolute path from `/`, owned by root. The
/// top-level directory (/run, /etc, …) pre-exists, so it is not created.
pub fn placed_root(src: String, sub: &str) -> File {
    File {
        src,
        dst: format!("/{sub}"),
        owner: "root".to_string(),
        group: "root".to_string(),
        dirs: rel_ancestors(sub)
            .into_iter()
            .skip(1)
            .map(|d| format!("/{d}"))
            .collect(),
    }
}

/// Cumulative ancestor directories of a relative path, leaf excluded:
/// `a/b/c` → `["a", "a/b"]`.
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

/// The facter report — the observed hardware truth. A missing report
/// means the host is not yet buildable.
fn facter_of(host_dir: &Path) -> Result<Option<serde_json::Value>> {
    let facter = host_dir.join("facter.json");
    if !facter.is_file() {
        return Ok(None);
    }
    let report =
        serde_json::from_str(&fs::read_to_string(&facter)?).context("parsing facter.json")?;
    Ok(Some(report))
}

/// All `.nix` files under a unit, sorted, excluding files in a placement tree
/// (`home/`, `root/`) — those are placed, not imported as modules.
fn nix_modules(dir: &Path) -> Result<Vec<PathBuf>> {
    Ok(walk(dir)?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "nix"))
        .filter(|p| tree_of(dir, p).is_none())
        .collect())
}

/// The placement trees a feature may carry, each fixing destination and owner.
/// A file belongs to the *first* of these on its path — outermost wins — so a
/// `root/` nested inside a `home/` tree is part of that home tree, not a second
/// placement; the tree a file lands in is unambiguous by construction.
const TREES: [&str; 2] = ["home", "root"];

/// The tree `p` belongs to and its path within that tree: the first `TREES`
/// component on the unit-relative path, and everything after it. `None` when
/// `p` lies under no tree — an ordinary config module. Skipping the components
/// before the tree lets a feature group its modules (`git/home/…`,
/// `nix/root/…`) without the grouping directory shadowing the tree.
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
            Err(e) => Some(Err(anyhow::Error::new(e).context(format!("walking {}", dir.display())))),
        })
        .collect()
}

pub fn rel(root: &Path, p: &Path) -> Result<String> {
    Ok(p.strip_prefix(root)
        .with_context(|| format!("{} lies outside the repo", p.display()))?
        .to_string_lossy()
        .into_owned())
}

/// `rel` as a validated `Subpath` into the pinned tree — relative and
/// `..`-free, so it can only ever name a file within the pin.
fn subpath(root: &Path, p: &Path) -> Result<Subpath> {
    Subpath::try_from(rel(root, p)?)
}

fn repo_root(data: Option<&Path>) -> Result<PathBuf> {
    if let Some(d) = data {
        let dir = d
            .canonicalize()
            .with_context(|| format!("resolving {}", d.display()))?;
        if !dir.join("clusters").is_dir() {
            bail!(
                "{} is not a cluster-data repo (no clusters/ directory)",
                dir.display()
            );
        }
        return Ok(dir);
    }
    let mut dir = std::env::current_dir()?;
    loop {
        if dir.join("clusters").is_dir() {
            return Ok(dir);
        }
        if !dir.pop() {
            bail!("not inside a cluster-data repo (no clusters/ directory above the cwd)");
        }
    }
}

/// A cluster is a directory `clusters/<name>/` holding `cluster.toml` (the
/// declaration) and `lock` (the generated artifact). Named, the cluster is
/// looked up directly; unnamed, the sole cluster is taken, and more than one
/// is an error — palm resolves whole clusters, never half of one.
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
        // Real features group modules into subdirs; the placement tree sits a
        // level (or more) down, not at the feature root.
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
        // A `root/` nested inside a home tree belongs to home, so the file is
        // placed once (as a home file), never doubled as a root placement.
        let unit = Path::new("/r/features/dev");
        let p = unit.join("home/.config/root/keymap.json");
        assert_eq!(
            tree_of(unit, &p),
            Some(("home", ".config/root/keymap.json".to_string()))
        );
    }
}
