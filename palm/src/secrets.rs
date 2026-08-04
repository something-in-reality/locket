//! Secrets at rest: a `.secret` is age-sealed to every host its placement
//! lands it on and to every cluster the repo declares, and travels inside the
//! closure. Every recipient is an endpoint id — one identity per citizen —
//! so what seals a file is the same value the mesh dials. The cluster
//! recipients are what makes the seed owner able to open and reseal whichever
//! cluster a verb names; placement is read across the whole repo, because
//! features and their sealed files are shared between clusters. Sealing is
//! `palm secret`'s one job; `apply` only ever validates — resealing rewrites
//! bytes, which moves the tree hash, which forces a rebuild, and that must be
//! an act, not a side effect.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use identity::{Cluster, Name, Root, Seed, age_identity, age_recipient};
use zeroize::Zeroizing;

use crate::manifest::Manifest;
use crate::resolve::Resolved;
use crate::tree;

/// The clusters the repo declares, in directory order — every cluster whose
/// recipient a `.secret` seals to, and whose declaration decides placement.
fn clusters(repo: &Path) -> Result<Vec<(Name, Manifest)>> {
    let dir = repo.join("clusters");
    let mut declared = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if !path.join("cluster.toml").is_file() {
            continue;
        }
        let name: Name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("a cluster directory has no name")?
            .parse()?;
        let text = std::fs::read_to_string(path.join("cluster.toml"))
            .with_context(|| format!("reading {}", path.join("cluster.toml").display()))?;
        let manifest = Manifest::parse(&text).with_context(|| format!("cluster `{name}`"))?;
        declared.push((name, manifest));
    }
    declared.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(declared)
}

/// The (cluster, host) pairs a tree-relative `src` is placed on, read
/// across every cluster of the repo — features and their sealed files are
/// shared. Pure in the declarations and the path, so it answers for a file
/// being sealed for the first time.
pub fn placed_hosts(repo: &Path, src: &str) -> Result<BTreeSet<(Name, Name)>> {
    let mut placed = BTreeSet::new();
    for (cluster, manifest) in clusters(repo)? {
        for (host, decl) in &manifest.nixos.hosts {
            let has_users = decl.users.iter().any(|u| u.as_str() != "root");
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
                    Some(("home", _)) => kind == "users" || has_users,
                    Some(_) => true,
                    None => false,
                }
            });
            if selected {
                placed.insert((cluster.clone(), host.clone()));
            }
        }
    }
    Ok(placed)
}

/// Every cluster of the repo, as the seed owner's identity in it — what opens
/// whatever [`seal`] wrote, from whichever cluster a verb names.
fn operator(root: &Seed<Root>, repo: &Path) -> Result<Vec<Seed<Cluster>>> {
    Ok(clusters(repo)?
        .iter()
        .map(|(name, _)| root.child(name))
        .collect())
}

/// The recipient set a `.secret` seals to: each placed host, and every
/// cluster of the repo — so the seed owner can always open and reseal. A file
/// placed nowhere (the repo's own credentials) seals to the clusters alone.
fn recipients_of(
    root: &Seed<Root>,
    repo: &Path,
    placed: &BTreeSet<(Name, Name)>,
) -> Result<Vec<age::ssh::Recipient>> {
    let mut recipients: Vec<age::ssh::Recipient> = operator(root, repo)?
        .iter()
        .map(|cluster| age_recipient(cluster.endpoint_id()))
        .collect();
    recipients.extend(
        placed
            .iter()
            .map(|(cluster, host)| age_recipient(root.child(cluster).child(host).endpoint_id())),
    );
    Ok(recipients)
}

/// Seal `plain` for the `.secret` at `path`, to its current recipient set.
pub fn seal(root: &Seed<Root>, repo: &Path, path: &Path, plain: &[u8]) -> Result<Vec<u8>> {
    let src = tree_relative(repo, path)?;
    let placed = placed_hosts(repo, &src)?;
    let recipients = recipients_of(root, repo, &placed)?;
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

/// Open sealed bytes as the seed owner: every `.secret` seals to every
/// cluster of the repo, so any of them opens it.
pub fn open(root: &Seed<Root>, repo: &Path, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let clusters = operator(root, repo)?;
    opens_with(
        sealed,
        clusters
            .iter()
            .map(|cluster| age_identity(&cluster.endpoint_key())),
    )
    .context(
        "opening with this seed; the file is sealed to a different one — pass the seed it was \
         sealed to, or run palm rotate to move every secret onto this one",
    )
}

/// Reseal the `.secret` at `path` in place, to its current recipient set.
pub fn reseal(root: &Seed<Root>, repo: &Path, path: &Path) -> Result<()> {
    let sealed = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let plain = open(root, repo, &sealed)?;
    std::fs::write(path, seal(root, repo, path, &plain)?)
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
pub fn validate(root: &Seed<Root>, resolved: &Resolved) -> Result<()> {
    let cluster = root.child(&resolved.lock.cluster.parse()?);
    // src → hosts of this cluster that carry it, from the lock itself.
    let mut carried: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (host, decl) in &resolved.lock.hosts {
        for file in &decl.files {
            if file.secret {
                carried.entry(&file.src).or_default().insert(host);
            }
        }
    }
    let identities: BTreeMap<&String, age::ssh::Identity> = resolved
        .lock
        .hosts
        .keys()
        .map(|host| {
            let seed = cluster.child(&host.parse()?);
            Ok((host, age_identity(&seed.endpoint_key())))
        })
        .collect::<Result<_>>()?;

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
        if open(root, &resolved.root, &sealed).is_err() {
            bail!("`{src}` does not open with this seed; every .secret seals to it — {reseal}");
        }
        for (host, identity) in &identities {
            let opens = opens_with(&sealed, [identity.clone()]).is_ok();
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

fn opens_with(
    sealed: &[u8],
    identities: impl IntoIterator<Item = age::ssh::Identity>,
) -> Result<Zeroizing<Vec<u8>>> {
    let identities: Vec<age::ssh::Identity> = identities.into_iter().collect();
    let mut plain = Zeroizing::new(Vec::new());
    age::Decryptor::new(sealed)
        .map_err(|e| anyhow!("reading age header: {e}"))?
        .decrypt(identities.iter().map(|i| i as &dyn age::Identity))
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

    /// A root of trust for the test: minted, because nothing here compares
    /// against a pinned vector — `identity` owns those.
    fn seed() -> Seed<Root> {
        Seed::<Root>::generate()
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

    /// The age identity of a host of the fixture cluster: its endpoint key,
    /// which is the whole of its identity.
    fn host(seed: &Seed<Root>, name: &str) -> age::ssh::Identity {
        age_identity(
            &seed
                .child(&"dev".parse().unwrap())
                .child(&name.parse().unwrap())
                .endpoint_key(),
        )
    }

    #[test]
    fn a_secret_seals_to_its_placement_and_validates() {
        let seed = seed();
        let repo = repo();
        let path = repo.path().join("features/net/root/etc/key.secret");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let sealed = seal(&seed, repo.path(), &path, b"hunter2").unwrap();
        std::fs::write(&path, &sealed).unwrap();

        // The seed opens it; the placed host opens it; the unplaced one
        // cannot.
        assert_eq!(&*open(&seed, repo.path(), &sealed).unwrap(), b"hunter2");
        assert_eq!(
            &*opens_with(&sealed, [host(&seed, "a")]).unwrap(),
            b"hunter2"
        );
        assert!(opens_with(&sealed, [host(&seed, "b")]).is_err());

        validate(&seed, &resolved(repo.path())).unwrap();
    }

    #[test]
    fn a_host_added_without_resealing_refuses_the_lock() {
        let seed = seed();
        let repo = repo();
        let path = repo.path().join("features/net/root/etc/key.secret");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let sealed = seal(&seed, repo.path(), &path, b"hunter2").unwrap();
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

        let err = validate(&seed, &resolved(repo.path())).unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("`b`"), "{err}");
        assert!(err.contains("not sealed to it"), "{err}");
        assert!(err.contains("palm secret"), "{err}");

        // The named reseal repairs it.
        reseal(&seed, repo.path(), &path).unwrap();
        validate(&seed, &resolved(repo.path())).unwrap();
    }

    #[test]
    fn a_stale_recipient_refuses_the_lock() {
        let seed = seed();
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
        let sealed = seal(&seed, repo.path(), &path, b"hunter2").unwrap();
        std::fs::write(&path, &sealed).unwrap();
        // …and b leaves it afterwards.
        std::fs::write(&manifest, &narrow).unwrap();

        let err = validate(&seed, &resolved(repo.path())).unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("still opens"), "{err}");

        reseal(&seed, repo.path(), &path).unwrap();
        validate(&seed, &resolved(repo.path())).unwrap();
    }

    /// A file placed nowhere — the repo's own push credential — seals to the
    /// clusters alone, so the seed owner opens it and no host does.
    #[test]
    fn an_unplaced_secret_seals_to_the_clusters_alone() {
        let seed = seed();
        let repo = repo();
        let path = repo.path().join("remote.secret");
        let sealed = seal(&seed, repo.path(), &path, b"push-token").unwrap();
        assert_eq!(&*open(&seed, repo.path(), &sealed).unwrap(), b"push-token");
        assert!(opens_with(&sealed, [host(&seed, "a")]).is_err());
    }

    /// Another seed opens nothing this one sealed — what `rotate` moves every
    /// secret across.
    #[test]
    fn a_foreign_seed_opens_nothing() {
        let repo = repo();
        let path = repo.path().join("remote.secret");
        let sealed = seal(&seed(), repo.path(), &path, b"push-token").unwrap();
        assert!(open(&seed(), repo.path(), &sealed).is_err());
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
