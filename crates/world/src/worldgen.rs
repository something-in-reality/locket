//! The one reader: walk the repo, validate the declarations, plan the world.
//!
//! This module is pure — it reads the repo and returns a plan; `effects`
//! applies plans. Validation happens here, against the declarations, so
//! evaluation downstream starts from a world already known to be coherent.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::model::{
    Account, Boot, Firmware, Leaf, Manifest, Placement, WORLD_VERSION, World, WorldComponent,
    WorldHost, sealed_blob,
};
use anyhow::{Context, Result, anyhow, bail};

pub struct Generated {
    pub world: World,
    /// The manifest the plan was read from, retained for renders that
    /// consume declarations directly (cloud resources).
    pub manifest: Manifest,
    pub rendered: String,
    pub path: PathBuf,
    pub changed: bool,
    pub root: PathBuf,
}

impl Generated {
    pub fn report(&self) {
        let members = self.world.hosts.values().filter(|h| !h.is_fresh()).count();
        println!(
            "world `{}`: {} hosts ({} member, {} fresh){} → {}",
            self.world.cluster,
            self.world.hosts.len(),
            members,
            self.world.hosts.len() - members,
            if self.changed {
                ", regenerated"
            } else {
                ", unchanged"
            },
            self.path.display()
        );
    }
}

pub fn plan(cluster: Option<&str>, data: Option<&Path>) -> Result<Generated> {
    let root = repo_root(data)?;
    let (name, manifest_path) = pick_cluster(&root, cluster)?;
    let text = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = Manifest::parse(&text)?;

    let mut hosts = BTreeMap::new();
    for (host, decl) in &manifest.hosts {
        hosts.insert(
            host.to_string(),
            host_world(&root, host.as_str(), decl, &manifest.cluster.baseline)?,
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

    let cache_key = fs::read_to_string(root.join("cache.pub"))
        .ok()
        .map(|s| s.trim().to_string());
    let operator = fs::read_to_string(root.join("operator.pub"))
        .ok()
        .map(|s| s.trim().to_string());

    let world = World {
        version: WORLD_VERSION,
        cluster: name,
        relay_url,
        cache_key,
        operator,
        hosts,
    };

    let path = root.join("world.json");
    let rendered = world.to_json()?;
    let changed = fs::read_to_string(&path)
        .map(|old| old != rendered)
        .unwrap_or(true);

    Ok(Generated {
        world,
        manifest,
        rendered,
        path,
        changed,
        root,
    })
}

/// One host's complete projection: the cluster baseline prepended to the
/// host's declared features, every feature validated against the repo,
/// hardware truth and identity read, every leaf and home file enumerated.
fn host_world(
    root: &Path,
    host: &str,
    decl: &crate::model::ManifestHost,
    baseline: &[crate::model::FeaturePath],
) -> Result<WorldHost> {
    let host_dir = root.join("hosts").join(host);
    let hardware = decl
        .hardware
        .as_ref()
        .map(|p| -> Result<PathBuf> {
            let leaf = root.join("hardware").join(format!("{p}.nix"));
            if !leaf.is_file() {
                bail!(
                    "host `{host}` names hardware profile `{p}` but hardware/{p}.nix does not exist"
                );
            }
            Ok(leaf)
        })
        .transpose()?;

    // The complete feature list: the cluster baseline first (membership
    // defaults, the mesh organ, the ssh transport — all declared as data in
    // `[cluster] baseline`), then this host's own features. The interpreter
    // receives this list verbatim; palm injects no feature by name.
    let features: Vec<String> = baseline
        .iter()
        .chain(decl.features.iter())
        .map(|f| f.to_string())
        .collect();
    for f in &features {
        if !root.join("features").join(f).is_dir() {
            bail!("host `{host}` declares feature `{f}` but features/{f}/ does not exist");
        }
    }

    let report = facter_of(&host_dir).with_context(|| format!("host `{host}`"))?;
    let system = report
        .as_ref()
        .map(|r| {
            r["system"]
                .as_str()
                .map(String::from)
                .context("facter.json has no `system` field")
        })
        .transpose()
        .with_context(|| format!("host `{host}`"))?;
    // A declared profile owns boot; otherwise the report decides.
    let boot = match (&report, &hardware) {
        (Some(r), None) => Some(boot_of(r, host)?),
        _ => None,
    };

    let endpoint = match fs::read_to_string(host_dir.join("id.pub")) {
        Ok(s) => Some(s.trim().to_string()),
        Err(_) => None,
    };

    let (leaves, accounts) = enumerate_leaves(root, hardware.as_deref(), &features)?;
    let (homes, mut sealed) = place_homes(root, host, &features, &accounts)?;
    sealed.extend(place_system_secrets(root, host, &features)?);
    let components = resolve_components(root, host, decl)?;

    let settings = match serde_json::to_value(&decl.settings)? {
        serde_json::Value::Object(map) => map,
        other => bail!("host `{host}`: settings serialized to {other:?}, expected an object"),
    };

    Ok(WorldHost {
        system,
        features,
        accounts,
        settings,
        endpoint,
        boot,
        leaves,
        homes,
        sealed,
        components,
    })
}

/// A system installs to exactly one disk; below this size nothing holds
/// a closure, so smaller block devices (cloud config drives) are not
/// candidates.
const INSTALL_FLOOR: u64 = 1 << 30;

/// The boot rule: one install-candidate disk, and the firmware the
/// installer booted under (facter emits `uefi` only when it did).
/// Ambiguity refuses loudly — a multi-disk machine declares a hardware
/// profile instead of trusting a guess.
fn boot_of(report: &serde_json::Value, host: &str) -> Result<Boot> {
    let empty = Vec::new();
    let disks = report["hardware"]["disk"].as_array().unwrap_or(&empty);
    let mut candidates = Vec::new();
    for disk in disks {
        let bytes = disk["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["type"] == "size")
            // sectors × sector-size, from external facter input: an
            // overflowing product is a corrupt report, not a real disk — fold
            // it to zero so it falls below the install floor rather than
            // wrapping into a plausible (wrong) size or panicking the daemon.
            .map(|r| {
                r["value_1"]
                    .as_u64()
                    .unwrap_or(0)
                    .checked_mul(r["value_2"].as_u64().unwrap_or(0))
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        if bytes >= INSTALL_FLOOR {
            candidates.push(disk);
        }
    }
    let disk = match candidates.as_slice() {
        [one] => one,
        [] => bail!("host `{host}`: no disk can hold a system — declare a hardware profile"),
        many => bail!(
            "host `{host}`: {} install-candidate disks — declare a hardware profile",
            many.len(),
        ),
    };
    let name = disk["sysfs_id"]
        .as_str()
        .and_then(|s| s.rsplit('/').next())
        .with_context(|| format!("host `{host}`: facter disk entry without sysfs_id"))?;
    // The boot disk's driver stack must reach the initrd or root never
    // mounts; hwinfo names drivers with dashes, modules with underscores.
    let modules = disk["drivers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str())
        .map(|d| d.replace('-', "_"))
        .collect();
    let firmware = if report.get("uefi").is_some() {
        Firmware::Efi
    } else {
        Firmware::Bios
    };
    Ok(Boot {
        device: format!("/dev/{name}"),
        firmware,
        modules,
    })
}

/// Component names resolve to artifacts in the data repo:
/// `components/<name>.wasm`. The resolver is the artifact-path decision's
/// single seam — a store-path scheme replaces this function, nothing else.
fn resolve_components(
    root: &Path,
    host: &str,
    decl: &crate::model::ManifestHost,
) -> Result<Vec<WorldComponent>> {
    decl.components
        .iter()
        .map(|c| {
            let path = format!("components/{c}.wasm");
            if !root.join(&path).is_file() {
                bail!("host `{host}` places component `{c}` but {path} does not exist");
            }
            Ok(WorldComponent {
                name: c.to_string(),
                path,
            })
        })
        .collect()
}

/// Config leaves in merge order — the hardware record, then each feature's
/// leaves in declared order — plus the accounts found along the way. A
/// users/<name> feature's default.nix is its account leaf; its other
/// leaves are ordinary. Each leaf is classified here (package vs module) so
/// the interpreter never reads a leaf's contents.
fn enumerate_leaves(
    root: &Path,
    hardware: Option<&Path>,
    features: &[String],
) -> Result<(Vec<Leaf>, Vec<Account>)> {
    let mut leaves = match hardware {
        Some(hw) => vec![classify_leaf(root, hw)?],
        None => Vec::new(),
    };
    let mut accounts = Vec::new();
    for f in features {
        let dir = root.join("features").join(f);
        let account_leaf = match f.strip_prefix("users/") {
            Some(user) => {
                let leaf = dir.join("default.nix");
                if !leaf.is_file() {
                    bail!("feature `{f}` declares no account (missing default.nix)");
                }
                accounts.push(Account {
                    name: user.to_string(),
                    leaf: rel(root, &leaf)?,
                });
                Some(leaf)
            }
            None => None,
        };
        for p in nix_leaves(&dir)? {
            if account_leaf.as_deref() == Some(p.as_path()) {
                continue;
            }
            leaves.push(classify_leaf(root, &p)?);
        }
    }
    Ok((leaves, accounts))
}

/// Classify one leaf by its contents: a bare leaf (empty, or only `{ }`)
/// installs `pkgs.<name>`; anything else is a module routed by the
/// interpreter. The package name is the leaf's stem, or its parent
/// directory when the leaf is `default.nix`.
fn classify_leaf(root: &Path, p: &Path) -> Result<Leaf> {
    let rel = rel(root, p)?;
    let text = fs::read_to_string(p).with_context(|| format!("reading leaf {rel}"))?;
    if is_bare(&text) {
        Ok(Leaf::Package {
            name: leaf_name(p)?,
        })
    } else {
        Ok(Leaf::Module { path: rel })
    }
}

/// The leaf's package name: the file stem, or the parent directory's name
/// when the file is `default.nix` (`dev/helix/default.nix` → `helix`).
fn leaf_name(p: &Path) -> Result<String> {
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .with_context(|| format!("leaf {} has no name", p.display()))?;
    if stem == "default" {
        p.parent()
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str())
            .map(String::from)
            .with_context(|| format!("leaf {} has no parent directory", p.display()))
    } else {
        Ok(stem.to_string())
    }
}

/// A leaf is bare — a package marker — when it carries no configuration:
/// the file is empty, or its only expression is the empty attrset `{ }`.
/// Nix comments and whitespace are not content.
fn is_bare(text: &str) -> bool {
    let stripped = strip_nix_trivia(text);
    stripped.is_empty() || stripped == "{}"
}

/// Drop Nix trivia — `/* … */` blocks, `#` line comments, and all
/// whitespace — leaving only significant characters. Bare leaves contain no
/// strings, so this need not track string context.
fn strip_nix_trivia(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    let mut in_block = false;
    let mut in_line = false;
    while let Some(c) = chars.next() {
        if in_block {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block = false;
            }
        } else if in_line {
            if c == '\n' {
                in_line = false;
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            in_block = true;
        } else if c == '#' {
            in_line = true;
        } else if !c.is_whitespace() {
            out.push(c);
        }
    }
    out
}

/// Home placement: a users/<name> feature's home tree applies to that
/// user; any other feature's home tree applies to every account on the
/// host except root. Plain files symlink into place; a `.secret` resolves
/// to a sealed placement (its `src` the per-host ciphertext, its `dst` the
/// home destination with the suffix dropped). Every destination is resolved
/// to an absolute path and owner here — the interpreter decides nothing.
fn place_homes(
    root: &Path,
    host: &str,
    features: &[String],
    accounts: &[Account],
) -> Result<(Vec<Placement>, Vec<Placement>)> {
    let humans: Vec<String> = accounts
        .iter()
        .map(|a| a.name.clone())
        .filter(|n| n != "root")
        .collect();
    let mut homes = Vec::new();
    let mut sealed = Vec::new();
    for f in features {
        let unit = root.join("features").join(f);
        let files = home_files(&unit)?;
        if files.is_empty() {
            continue;
        }
        let targets = match f.strip_prefix("users/") {
            Some(user) => vec![user.to_string()],
            None => humans.clone(),
        };
        for u in &targets {
            let owner = Owner::of(u);
            for p in &files {
                let rel_path = home_dst(&unit, p)?;
                if p.extension().is_some_and(|x| x == "secret") {
                    let secret_rel = rel_path.strip_suffix(".secret").unwrap_or(&rel_path);
                    let src = sealed_blob(host, &rel(root, p)?);
                    sealed.push(placement(&owner, src, secret_rel));
                } else {
                    homes.push(placement(&owner, rel(root, p)?, &rel_path));
                }
            }
        }
    }
    Ok((homes, sealed))
}

/// Host-scoped sealed system secrets: every `.secret` under a selected
/// feature's `system/` tree, resolved to the absolute path that mirrors its
/// position (`system/run/secrets/x.secret` → `/run/secrets/x`), root-owned.
/// A system secret belongs to the machine, not an account; the same
/// mechanism as home secrets, a different destination.
fn place_system_secrets(root: &Path, host: &str, features: &[String]) -> Result<Vec<Placement>> {
    let mut out = Vec::new();
    for f in features {
        let unit = root.join("features").join(f);
        for p in system_secret_files(&unit)? {
            let under = tree_dst(&unit, &p, "system")?;
            let secret_rel = under.strip_suffix(".secret").unwrap_or(&under);
            let dst = format!("/{secret_rel}");
            // The leaf's directory chain, minus the pre-existing top-level
            // root (/run, /etc, …), each created root-owned.
            let dirs = rel_ancestors(secret_rel)
                .into_iter()
                .skip(1)
                .map(|d| format!("/{d}"))
                .collect();
            out.push(Placement {
                src: sealed_blob(host, &rel(root, &p)?),
                dst,
                owner: "root".to_string(),
                group: "root".to_string(),
                dirs,
            });
        }
    }
    Ok(out)
}

/// A placement's principal: who owns the placed file and the directories made
/// for it. A home tree's owner fixes its group and its home base together, so
/// the three cannot drift — only `root:root` and `<user>:users` arise.
enum Owner {
    Root,
    User(String),
}

impl Owner {
    /// The principal owning a home tree placed for `user` — root or a human.
    fn of(user: &str) -> Owner {
        if user == "root" {
            Owner::Root
        } else {
            Owner::User(user.to_string())
        }
    }

    fn name(&self) -> &str {
        match self {
            Owner::Root => "root",
            Owner::User(u) => u,
        }
    }

    fn group(&self) -> &str {
        match self {
            Owner::Root => "root",
            Owner::User(_) => "users",
        }
    }

    /// The home directory this principal's home tree resolves under.
    fn home(&self) -> String {
        match self {
            Owner::Root => "/root".to_string(),
            Owner::User(u) => format!("/home/{u}"),
        }
    }
}

/// A placement under a home tree: `dst` and its ancestor directories made
/// absolute by prefixing the owner's home, owned by that principal.
fn placement(owner: &Owner, src: String, rel_path: &str) -> Placement {
    let base = owner.home();
    Placement {
        src,
        dst: format!("{base}/{rel_path}"),
        owner: owner.name().to_string(),
        group: owner.group().to_string(),
        dirs: rel_ancestors(rel_path)
            .into_iter()
            .map(|d| format!("{base}/{d}"))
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
/// means the host is fresh.
fn facter_of(host_dir: &Path) -> Result<Option<serde_json::Value>> {
    let facter = host_dir.join("facter.json");
    if !facter.is_file() {
        return Ok(None);
    }
    let report =
        serde_json::from_str(&fs::read_to_string(&facter)?).context("parsing facter.json")?;
    Ok(Some(report))
}

/// All `.nix` files under a unit, sorted, excluding `home/` trees.
fn nix_leaves(dir: &Path) -> Result<Vec<PathBuf>> {
    Ok(walk(dir)?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "nix"))
        .filter(|p| !under_home(dir, p))
        .collect())
}

/// All files under any `home/` tree of a unit, sorted.
fn home_files(dir: &Path) -> Result<Vec<PathBuf>> {
    Ok(walk(dir)?
        .into_iter()
        .filter(|p| under_home(dir, p))
        .collect())
}

/// The placement trees a feature may carry. A file belongs to the *first* of
/// these on its path — outermost wins — so a `system/` nested inside a `home/`
/// tree is part of that home tree, never a second system placement; the tree
/// a file lands in is unambiguous by construction.
const TREES: [&str; 2] = ["home", "system"];

/// The tree `p` belongs to and its path within that tree: the first `TREES`
/// component on the unit-relative path, and everything after it. `None` when
/// `p` lies under no tree — an ordinary config leaf. Skipping the components
/// before the tree lets a feature group its leaves (`git/home/…`,
/// `nix/system/…`) without the grouping directory shadowing the tree.
fn tree_of(unit: &Path, p: &Path) -> Option<(&'static str, String)> {
    let rel = p.strip_prefix(unit).ok()?;
    let mut comps = rel.components();
    let tree = comps
        .by_ref()
        .find_map(|c| TREES.iter().copied().find(|&t| c.as_os_str() == t))?;
    Some((tree, comps.as_path().to_string_lossy().into_owned()))
}

/// All `.secret` files under a unit's `system/` tree, sorted. A non-secret
/// file there is an error: `system/` carries sealed secrets only — plain
/// system state is a module (`system.`/`nixos.` options), never a placed
/// file at a system path.
fn system_secret_files(unit: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in walk(unit)? {
        match tree_of(unit, &p) {
            Some(("system", _)) if p.extension().is_some_and(|x| x == "secret") => out.push(p),
            Some(("system", _)) => bail!(
                "{} is not a secret — a feature's system/ tree carries .secret files only",
                p.display()
            ),
            _ => {}
        }
    }
    Ok(out)
}

fn under_home(unit: &Path, p: &Path) -> bool {
    matches!(tree_of(unit, p), Some(("home", _)))
}

/// The home tree's sub-path of `p` — its destination within the user's home.
fn home_dst(unit: &Path, p: &Path) -> Result<String> {
    tree_dst(unit, p, "home")
}

/// `p`'s path within the unit's `<name>/` tree, or an error when `p` does not
/// lie in that tree.
fn tree_dst(unit: &Path, p: &Path, name: &str) -> Result<String> {
    match tree_of(unit, p) {
        Some((tree, sub)) if tree == name => Ok(sub),
        _ => bail!("{} has no {name}/ tree", p.display()),
    }
}

/// Deterministic recursive walk of a tree (sorted at every level), every
/// file path returned. The reader's leaf/home/secret enumerations are built
/// on it, and `deploy`'s sealed-blob pruning reuses it so both enumerate the
/// same tree the same way.
pub fn walk(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p)?);
        } else {
            out.push(p);
        }
    }
    Ok(out)
}

fn rel(root: &Path, p: &Path) -> Result<String> {
    Ok(p.strip_prefix(root)
        .with_context(|| format!("{} lies outside the repo", p.display()))?
        .to_string_lossy()
        .into_owned())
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

fn pick_cluster(root: &Path, name: Option<&str>) -> Result<(String, PathBuf)> {
    if let Some(n) = name {
        let p = root.join("clusters").join(format!("{n}.toml"));
        if !p.is_file() {
            bail!("no such cluster: {}", p.display());
        }
        return Ok((n.to_string(), p));
    }
    let manifests: Vec<_> = fs::read_dir(root.join("clusters"))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .context("reading clusters/")?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        // `<name>.bootstrap.toml` is the cluster's transport sidecar, not
        // a manifest.
        .filter(|p| {
            !p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(".bootstrap.toml"))
        })
        .collect();
    match manifests.as_slice() {
        [one] => {
            let stem = one
                .file_stem()
                .ok_or_else(|| anyhow!("{} has no file stem", one.display()))?
                .to_string_lossy()
                .into_owned();
            Ok((stem, one.clone()))
        }
        [] => bail!("clusters/ holds no manifest"),
        many => bail!(
            "clusters/ holds {} manifests — name one: {}",
            many.len(),
            many.iter()
                .filter_map(|p| p.file_stem())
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
    fn home_dst_is_the_path_after_the_units_home_component() {
        let unit = Path::new("/home/dyl/infra/features/dev/claude-code");
        let p = unit.join("home/.claude/CLAUDE.md");
        assert_eq!(home_dst(unit, &p).unwrap(), ".claude/CLAUDE.md");
    }

    #[test]
    fn home_dst_refuses_a_file_outside_any_home_tree() {
        let unit = Path::new("/home/dyl/infra/features/dev/zsh");
        let p = unit.join("default.nix");
        assert!(home_dst(unit, &p).is_err());
    }

    #[test]
    fn bare_leaves_are_empty_or_only_an_empty_attrset() {
        assert!(is_bare(""));
        assert!(is_bare("\n  \n"));
        assert!(is_bare("{ }\n"));
        assert!(is_bare("{}"));
        assert!(is_bare("# helix editor\n"));
        assert!(is_bare("# the package only\n{ }\n"));
        assert!(is_bare("/* block */\n{ }"));
        assert!(!is_bare("{ nixos.services.foo.enable = true; }"));
        assert!(!is_bare("{ environment.systemPackages = [ pkgs.foo ]; }"));
        assert!(!is_bare("{ pkgs, ... }: { }"));
    }

    #[test]
    fn leaf_name_is_the_stem_or_the_parent_for_default_nix() {
        assert_eq!(leaf_name(Path::new("features/dev/gh.nix")).unwrap(), "gh");
        assert_eq!(
            leaf_name(Path::new("features/dev/helix/default.nix")).unwrap(),
            "helix"
        );
    }

    #[test]
    fn tree_dst_reads_the_path_after_the_named_component() {
        let unit = Path::new("/home/dyl/infra/features/base/nix");
        let p = unit.join("system/run/secrets/nix-access-tokens.secret");
        assert_eq!(
            tree_dst(unit, &p, "system").unwrap(),
            "run/secrets/nix-access-tokens.secret"
        );
    }

    #[test]
    fn a_tree_is_found_below_grouping_dirs() {
        // Real features group leaves into subdirs; the placement tree sits a
        // level (or more) down, not at the feature root.
        let unit = Path::new("/r/features/dev");
        assert_eq!(
            home_dst(unit, &unit.join("git/home/.config/git/config")).unwrap(),
            ".config/git/config"
        );
        assert_eq!(
            tree_dst(
                unit,
                &unit.join("nix/system/run/secrets/x.secret"),
                "system"
            )
            .unwrap(),
            "run/secrets/x.secret"
        );
    }

    #[test]
    fn the_outermost_tree_wins() {
        // A `system/` nested inside a home tree belongs to home, so the file
        // is placed once (as a home file), never doubled as a system secret.
        let unit = Path::new("/r/features/dev");
        let p = unit.join("home/.config/system/keymap.json");
        assert_eq!(home_dst(unit, &p).unwrap(), ".config/system/keymap.json");
        assert!(tree_dst(unit, &p, "system").is_err());
    }

    #[test]
    fn system_secret_files_refuse_a_plain_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let unit = dir.path();
        let plain = unit.join("system/etc/foo.conf");
        std::fs::create_dir_all(plain.parent().unwrap()).unwrap();
        std::fs::write(&plain, "x").unwrap();
        assert!(system_secret_files(unit).is_err());
    }

    #[test]
    fn system_secret_files_ignore_a_nested_system_dir() {
        // `system/` names only the feature's top-level tree; a `system/`
        // deeper down (here inside a home dotfile path) carries no system
        // secret and must not trip the secrets-only guard.
        let dir = tempfile::tempdir().expect("tempdir");
        let unit = dir.path();
        let nested = unit.join("home/.config/system/keymap.json");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "{}").unwrap();
        assert!(system_secret_files(unit).unwrap().is_empty());
    }

    fn disk(name: &str, sectors: u64) -> serde_json::Value {
        serde_json::json!({
            "sysfs_id": format!("/class/block/{name}"),
            "drivers": ["virtio-pci", "virtio_blk"],
            "resources": [{ "type": "size", "unit": "sectors",
                            "value_1": sectors, "value_2": 512 }],
        })
    }

    #[test]
    fn boot_rule_takes_the_one_candidate_and_ignores_config_drives() {
        let report = serde_json::json!({
            "hardware": { "disk": [disk("vdb", 964), disk("vda", 125829120)] },
        });
        let boot = boot_of(&report, "h").unwrap();
        assert_eq!(boot.device, "/dev/vda");
        assert_eq!(boot.firmware, Firmware::Bios);
        assert_eq!(boot.modules, ["virtio_pci", "virtio_blk"]);
    }

    #[test]
    fn boot_rule_reads_uefi_presence_as_the_boot_mode() {
        let report = serde_json::json!({
            "uefi": { "supported": true },
            "hardware": { "disk": [disk("vda", 134217728)] },
        });
        assert_eq!(boot_of(&report, "h").unwrap().firmware, Firmware::Efi);
    }

    #[test]
    fn boot_rule_refuses_ambiguity_and_emptiness() {
        let two = serde_json::json!({
            "hardware": { "disk": [disk("sda", 1 << 30), disk("sdb", 1 << 30)] },
        });
        assert!(boot_of(&two, "h").is_err());
        let none = serde_json::json!({ "hardware": { "disk": [disk("vdb", 964)] } });
        assert!(boot_of(&none, "h").is_err());
    }
}
