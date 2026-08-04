//! Secrets at rest: a `.secret` is age-sealed to every host its placement
//! lands it on, plus the seed's own recipient, and travels inside the
//! closure. Sealing is `palm secret`'s one job; `apply` only ever validates
//! — resealing rewrites bytes, which moves the tree hash, which forces a
//! rebuild, and that must be an act, not a side effect.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};
use protocol::HostRoot;
use zeroize::Zeroizing;

use crate::manifest::Manifest;
use crate::resolve::Resolved;
use crate::seed::{Seed, host_root, secret_root};
use crate::tree;

/// The (cluster, host) pairs a tree-relative `src` is placed on, read
/// across every cluster of the repo — features and their sealed files are
/// shared. Pure in the declarations and the path, so it answers for a file
/// being sealed for the first time.
pub fn placed_hosts(repo: &Path, src: &str) -> Result<BTreeSet<(String, String)>> {
    let mut placed = BTreeSet::new();
    let clusters = repo.join("clusters");
    for entry in
        std::fs::read_dir(&clusters).with_context(|| format!("reading {}", clusters.display()))?
    {
        let dir = entry?.path();
        if !dir.join("cluster.toml").is_file() {
            continue;
        }
        let cluster = dir
            .file_name()
            .and_then(|s| s.to_str())
            .context("a cluster directory has no name")?
            .to_string();
        let text = std::fs::read_to_string(dir.join("cluster.toml"))
            .with_context(|| format!("reading {}", dir.join("cluster.toml").display()))?;
        let manifest = Manifest::parse(&text).with_context(|| format!("cluster `{cluster}`"))?;
        for (host, decl) in &manifest.nixos.hosts {
            let has_humans = decl.users.iter().any(|u| u.as_str() != "root");
            let selected = [
                ("features", &decl.features),
                ("settings", &decl.settings),
                ("users", &decl.users),
            ]
            .into_iter()
            .flat_map(|(kind, names)| names.iter().map(move |n| (kind, n)))
            .any(|(kind, name)| {
                let unit = PathBuf::from(kind).join(name.as_str());
                match tree::tree_of(&unit, Path::new(src)) {
                    Some(("home", _)) => kind == "users" || has_humans,
                    Some(_) => true,
                    None => false,
                }
            });
            if selected {
                placed.insert((cluster.clone(), host.as_str().to_string()));
            }
        }
    }
    Ok(placed)
}

/// The recipient set a `.secret` seals to: each placed host, and the seed —
/// which can therefore always open and reseal. A file placed nowhere (the
/// repo's own credentials) seals to the seed alone.
fn recipients_of(seed: &Seed, placed: &BTreeSet<(String, String)>) -> Vec<age::x25519::Recipient> {
    let mut roots: Vec<HostRoot> = vec![secret_root(seed)];
    roots.extend(
        placed
            .iter()
            .map(|(cluster, host)| host_root(seed, cluster, host)),
    );
    roots
        .iter()
        .map(|root| {
            age::x25519::Recipient::from_str(&mesh::identity::secret_recipient(root))
                .expect("a derived recipient parses")
        })
        .collect()
}

/// Seal `plain` for the `.secret` at `path`, to its current recipient set.
pub fn seal(seed: &Seed, repo: &Path, path: &Path, plain: &[u8]) -> Result<Vec<u8>> {
    let src = tree_relative(repo, path)?;
    let placed = placed_hosts(repo, &src)?;
    let recipients = recipients_of(seed, &placed);
    let dyn_recipients = recipients.iter().map(|r| r as &dyn age::Recipient);
    let mut sealed = Vec::new();
    let mut writer = age::Encryptor::with_recipients(dyn_recipients)
        .map_err(|e| anyhow!("age encryptor: {e}"))?
        .wrap_output(&mut sealed)
        .map_err(|e| anyhow!("age wrap: {e}"))?;
    writer.write_all(plain).context("sealing plaintext")?;
    writer.finish().context("finishing seal")?;
    Ok(sealed)
}

/// Open sealed bytes with the seed's own recipient half.
pub fn open(seed: &Seed, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let identity = seed_identity(seed)?;
    opens_with(sealed, &identity).context(
        "opening with this seed; the file is sealed to a different one — pass the seed it was \
         sealed to, or run palm rotate to move every secret onto this one",
    )
}

/// Reseal the `.secret` at `path` in place, to its current recipient set.
pub fn reseal(seed: &Seed, repo: &Path, path: &Path) -> Result<()> {
    let sealed = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let plain = open(seed, &sealed)?;
    std::fs::write(path, seal(seed, repo, path, &plain)?)
        .with_context(|| format!("resealing {}", path.display()))
}

/// The tree-relative form of a `.secret` path, however the caller spelled
/// it.
fn tree_relative(repo: &Path, path: &Path) -> Result<String> {
    let repo = repo.canonicalize().context("resolving the repo root")?;
    let path = path
        .canonicalize()
        .or_else(|_| {
            // A file being sealed for the first time does not exist yet;
            // resolve its parent instead.
            let parent = path.parent().unwrap_or(Path::new("."));
            Ok::<_, anyhow::Error>(
                parent
                    .canonicalize()
                    .with_context(|| format!("resolving {}", parent.display()))?
                    .join(path.file_name().context("a secret path names no file")?),
            )
        })
        .with_context(|| format!("resolving {}", path.display()))?;
    Ok(path
        .strip_prefix(&repo)
        .with_context(|| {
            format!(
                "{} lies outside the data repo; palm seals files inside it — pass a path \
                 under the repo root",
                path.display()
            )
        })?
        .to_string_lossy()
        .into_owned())
}

/// Validate every secret the resolved cluster places: each carrying host
/// opens it, no other host of the cluster does, and the seed itself opens
/// it. Refuses the lock by naming the reseal to run — and catches both
/// directions: a host added without resealing would receive a secret it
/// cannot open, and a host removed without resealing could still open what
/// it should not.
pub fn validate(seed: &Seed, resolved: &Resolved) -> Result<()> {
    let cluster = &resolved.lock.cluster;
    // src → hosts of this cluster that carry it, from the lock itself.
    let mut carried: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (host, decl) in &resolved.lock.hosts {
        for file in &decl.files {
            if file.secret {
                carried.entry(&file.src).or_default().insert(host);
            }
        }
    }
    let identities: BTreeMap<&String, age::x25519::Identity> = resolved
        .lock
        .hosts
        .keys()
        .map(|host| {
            let root = host_root(seed, cluster, host);
            let identity = age::x25519::Identity::from_str(&mesh::identity::secret_identity(&root))
                .expect("a derived identity parses");
            (host, identity)
        })
        .collect();

    for (src, carriers) in carried {
        let path = resolved.root.join(src);
        let sealed = std::fs::read(&path).with_context(|| {
            format!(
                "reading {}; every placed .secret travels in the closure — seal it with \
                 palm secret",
                path.display()
            )
        })?;
        let reseal = format!(
            "reseal it: palm secret --path {} --cluster {} --seed <seed>",
            path.display(),
            resolved.path.parent().unwrap_or(&resolved.root).display(),
        );
        if open(seed, &sealed).is_err() {
            bail!("`{src}` does not open with this seed; every .secret seals to it — {reseal}");
        }
        for (host, identity) in &identities {
            let opens = opens_with(&sealed, identity).is_ok();
            let carries = carriers.contains(host.as_str());
            if carries && !opens {
                bail!(
                    "`{src}` is placed on `{host}` and is not sealed to it; the host would \
                     fail to open it at activation — {reseal}"
                );
            }
            if !carries && opens {
                bail!(
                    "`{src}` is not placed on `{host}` and still opens for it; the host is a \
                     stale recipient — {reseal}"
                );
            }
        }
    }
    Ok(())
}

fn seed_identity(seed: &Seed) -> Result<age::x25519::Identity> {
    age::x25519::Identity::from_str(&mesh::identity::secret_identity(&secret_root(seed)))
        .map_err(|e| anyhow!("seed identity: {e}"))
}

fn opens_with(sealed: &[u8], identity: &age::x25519::Identity) -> Result<Zeroizing<Vec<u8>>> {
    let mut plain = Zeroizing::new(Vec::new());
    age::Decryptor::new(sealed)
        .map_err(|e| anyhow!("reading age header: {e}"))?
        .decrypt(std::iter::once(identity as &dyn age::Identity))
        .map_err(|e| anyhow!("decrypting: {e}"))?
        .read_to_end(&mut plain)
        .context("reading decrypted stream")?;
    Ok(plain)
}

/// Every `.secret` in the repo, roots and repo-level files alike — what
/// `rotate` reseals.
pub fn all_secrets(repo: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in walkdir::WalkDir::new(repo)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| e.file_name() != ".git")
    {
        let entry = entry.with_context(|| format!("walking {}", repo.display()))?;
        if entry.file_type().is_file()
            && entry.path().extension().is_some_and(|x| x == tree::SECRET)
        {
            out.push(entry.into_path());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve;
    use protocol::lock::{NixpkgsPin, TreePin};

    fn seed() -> Seed {
        Seed::test_only([7u8; 32])
    }

    fn write(root: &Path, rel: &str, body: &[u8]) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// Two hosts, one sharing a feature with a secret; `b` carries nothing
    /// secret.
    fn repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        write(
            repo.path(),
            "clusters/dev/cluster.toml",
            br#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            features = ["net"]
            [nixos.hosts.b]
            placement = "metal"
            architecture = "x86_64"
            "#,
        );
        write(repo.path(), "features/net/default.nix", b"{ }\n");
        repo
    }

    fn resolved(repo: &Path) -> resolve::Resolved {
        resolve::resolve(
            &repo.join("clusters/dev"),
            resolve::Pins {
                nixpkgs: NixpkgsPin::github(
                    "nixos-unstable".into(),
                    "rev".into(),
                    "sha256-0".into(),
                ),
                tree: TreePin::of("sha256-0".into()),
                images: Default::default(),
            },
        )
        .unwrap()
    }

    #[test]
    fn a_secret_seals_to_its_placement_and_validates() {
        let repo = repo();
        let path = repo.path().join("features/net/root/etc/key.secret");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let sealed = seal(&seed(), repo.path(), &path, b"hunter2").unwrap();
        std::fs::write(&path, &sealed).unwrap();

        // The seed opens it; the placed host opens it; the unplaced one
        // cannot.
        assert_eq!(&*open(&seed(), &sealed).unwrap(), b"hunter2");
        let a = host_root(&seed(), "dev", "a");
        let a_id = age::x25519::Identity::from_str(&mesh::identity::secret_identity(&a)).unwrap();
        assert_eq!(&*opens_with(&sealed, &a_id).unwrap(), b"hunter2");
        let b = host_root(&seed(), "dev", "b");
        let b_id = age::x25519::Identity::from_str(&mesh::identity::secret_identity(&b)).unwrap();
        assert!(opens_with(&sealed, &b_id).is_err());

        validate(&seed(), &resolved(repo.path())).unwrap();
    }

    #[test]
    fn a_host_added_without_resealing_refuses_the_lock() {
        let repo = repo();
        let path = repo.path().join("features/net/root/etc/key.secret");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let sealed = seal(&seed(), repo.path(), &path, b"hunter2").unwrap();
        std::fs::write(&path, &sealed).unwrap();

        // b joins the feature after the seal.
        let manifest = repo.path().join("clusters/dev/cluster.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(
            &manifest,
            text.replace(
                "architecture = \"x86_64\"\n",
                "architecture = \"x86_64\"\nfeatures = [\"net\"]\n",
            ),
        )
        .unwrap();

        let err = validate(&seed(), &resolved(repo.path())).unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("`b`"), "{err}");
        assert!(err.contains("not sealed to it"), "{err}");
        assert!(err.contains("palm secret"), "{err}");

        // The named reseal repairs it.
        reseal(&seed(), repo.path(), &path).unwrap();
        validate(&seed(), &resolved(repo.path())).unwrap();
    }

    #[test]
    fn a_stale_recipient_refuses_the_lock() {
        let repo = repo();
        let path = repo.path().join("features/net/root/etc/key.secret");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Sealed while b carried the feature…
        let manifest = repo.path().join("clusters/dev/cluster.toml");
        let wide = std::fs::read_to_string(&manifest).unwrap().replace(
            "architecture = \"x86_64\"\n",
            "architecture = \"x86_64\"\nfeatures = [\"net\"]\n",
        );
        let narrow = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, &wide).unwrap();
        let sealed = seal(&seed(), repo.path(), &path, b"hunter2").unwrap();
        std::fs::write(&path, &sealed).unwrap();
        // …and b leaves it afterwards.
        std::fs::write(&manifest, &narrow).unwrap();

        let err = validate(&seed(), &resolved(repo.path())).unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("still opens"), "{err}");

        reseal(&seed(), repo.path(), &path).unwrap();
        validate(&seed(), &resolved(repo.path())).unwrap();
    }

    #[test]
    fn an_unplaced_secret_seals_to_the_seed_alone() {
        let repo = repo();
        let path = repo.path().join("remote.secret");
        let sealed = seal(&seed(), repo.path(), &path, b"push-token").unwrap();
        assert_eq!(&*open(&seed(), &sealed).unwrap(), b"push-token");
        let a = host_root(&seed(), "dev", "a");
        let a_id = age::x25519::Identity::from_str(&mesh::identity::secret_identity(&a)).unwrap();
        assert!(opens_with(&sealed, &a_id).is_err());
    }

    #[test]
    fn rotate_walks_every_secret() {
        let repo = repo();
        write(repo.path(), "remote.secret", b"x");
        write(repo.path(), "features/net/root/etc/key.secret", b"y");
        let found = all_secrets(repo.path()).unwrap();
        assert_eq!(found.len(), 2);
    }
}
