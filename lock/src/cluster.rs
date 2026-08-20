//! The cluster directory: `<repo>/clusters/<name>`, what every verb takes. One
//! path names the cluster and locates the data repo around it, and opening it
//! is where that reading is held — once, for the whole crate.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use identity::Name;

use crate::manifest::Manifest;
use crate::{Hash, Lock};

/// The file a cluster's lock is written to.
const LOCK: &str = "cluster.lock";
/// The file a cluster's declaration is written in.
pub(crate) const MANIFEST: &str = "cluster.toml";
/// The directory a data repo holds its clusters in.
const CLUSTERS: &str = "clusters";
/// The directory a cluster commits its rewrapped blobs to.
const SECRETS: &str = "secrets";

/// A cluster, opened: the data repo it sits in, its name, and its directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cluster {
    repo: PathBuf,
    name: Name,
    dir: PathBuf,
}

impl Cluster {
    /// The cluster at `dir`. The path is resolved, held to
    /// `<repo>/clusters/<name>`, and its declaration is required to be there —
    /// so every later read in this crate takes a cluster that exists.
    pub fn open(dir: &Path) -> Result<Self> {
        let dir = dir
            .canonicalize()
            .with_context(|| format!("resolving {}", dir.display()))?;
        if !dir.join(MANIFEST).is_file() {
            bail!(
                "{} holds no {MANIFEST}; every verb takes a cluster directory — pass \
                 --cluster <repo>/{CLUSTERS}/<name>, then re-run",
                dir.display()
            );
        }
        let name: Name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| {
                anyhow!(
                    "{} has no final path component to name the cluster — pass \
                     --cluster <repo>/{CLUSTERS}/<name>, then re-run",
                    dir.display()
                )
            })?
            .parse()?;
        let repo = match (
            dir.parent().and_then(Path::file_name),
            dir.parent().and_then(Path::parent),
        ) {
            (Some(c), Some(repo)) if c == CLUSTERS => repo.to_path_buf(),
            _ => bail!(
                "{} does not sit under {CLUSTERS}/; a cluster is <repo>/{CLUSTERS}/<name> — pass \
                 a directory inside the data repo, then re-run",
                dir.display()
            ),
        };
        Ok(Cluster { repo, name, dir })
    }

    /// Every cluster the data repo declares, by name.
    pub fn all(repo: &Path) -> Result<Vec<Self>> {
        let dir = repo.join(CLUSTERS);
        let mut declared: Vec<Cluster> = std::fs::read_dir(&dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .map(|entry| Ok(entry?.path()))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .filter(|path| path.join(MANIFEST).is_file())
            .map(|path| Cluster::open(&path))
            .collect::<Result<_>>()?;
        declared.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(declared)
    }

    /// The data repo the cluster sits in.
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// The cluster's name — its directory's, and the seed level it derives.
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// The cluster directory itself.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the cluster's lock is written — the path a verb that authors one
    /// writes to.
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(LOCK)
    }

    /// Where the cluster commits a sealed blob: `<dir>/secrets/<hash>`. The
    /// one spelling of the layout the lock's hashes address — a verb that
    /// seals writes here, and [`Cluster::sealed`] reads.
    pub fn secret_path(&self, hash: Hash) -> PathBuf {
        self.dir.join(SECRETS).join(hash.to_string())
    }

    /// The cluster's committed lock, verified: it parses, it is the lock this
    /// declaration and this tree build under its own resolutions, and every
    /// blob it names is committed at the address it names. The one
    /// verification there is — checking a working tree is this call, and so is
    /// the builder's reading of a fetched revision.
    ///
    /// Verification is seedless by design, so the carried resolutions — the
    /// pins and the identity cards — are lifted as written and compared to
    /// themselves. A substituted card that is a well-formed endpoint id
    /// verifies clean and moves no digest; only the seed holder's re-authoring
    /// derives the cards afresh and shows the substitution as a difference.
    pub fn lock(&self) -> Result<Lock> {
        let path = self.lock_path();
        let committed = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "reading {}; every verb reads the committed lock — author it, then re-run",
                path.display()
            )
        })?;
        let lock = Lock::parse(&committed).with_context(|| path.display().to_string())?;
        if Lock::build(self, lock.resolutions())? != lock {
            bail!(
                "{} is not the lock this declaration and tree author — re-author the lock, then \
                 re-run",
                path.display()
            );
        }
        // The bytes, not the plaintext: opening a blob needs a seed and
        // verification has none by design, so the address is the whole check.
        for secret in lock.secrets() {
            for (host, hash) in &secret.sealed {
                self.sealed(*hash)
                    .with_context(|| format!("the lock seals `{}` for `{host}`", secret.src))?;
            }
        }
        Ok(lock)
    }

    /// The sealed blob `hash` addresses, as the cluster commits it. The bytes
    /// are held to the address, so a blob that travelled or was edited is a
    /// refusal here — the one public reading of sealed bytes.
    pub fn sealed(&self, hash: Hash) -> Result<Vec<u8>> {
        let path = self.secret_path(hash);
        let bytes = std::fs::read(&path).with_context(|| {
            format!(
                "no blob is committed at {} — commit the blob, or re-author the lock with the \
                 seed, then re-run",
                path.display()
            )
        })?;
        let found = Hash::of(&bytes);
        if found != hash {
            bail!(
                "{} holds {found} and is addressed as {hash}; a blob is addressed by its bytes — \
                 restore the blob, or re-author the lock with the seed, then re-run",
                path.display()
            );
        }
        Ok(bytes)
    }

    /// Every sealed blob `host` carries: where each lands, and the bytes
    /// committed for it. The one join between a host's spec, the lock's
    /// `[[secrets]]` and the blobs on disk.
    ///
    /// Placement decides the audience, so a host's own spec is the whole of
    /// what it is sealed. Against a lock [`Cluster::lock`] verified, neither
    /// refusal below can fire: the walk derives `[[secrets]]` from the same
    /// placements the spec renders, and validation holds every seal to its
    /// audience exactly.
    pub fn sealed_for(&self, lock: &Lock, host: &Name) -> Result<Vec<(String, Vec<u8>)>> {
        let spec = lock.spec(host)?;
        spec.files
            .iter()
            .filter(|file| file.secret)
            .map(|file| {
                let sealed = lock
                    .secrets()
                    .iter()
                    .find(|secret| secret.src == file.src)
                    .with_context(|| format!("the lock seals no `{}`", file.src))?;
                let hash = *sealed
                    .sealed
                    .get(host)
                    .with_context(|| format!("`{}` is not sealed for `{host}`", file.src))?;
                Ok((file.dst.clone(), self.sealed(hash)?))
            })
            .collect()
    }

    /// The nixpkgs branch the declaration names — the one value a pin is
    /// resolved from, and the only reason a verb reads the declaration.
    pub fn nixpkgs(&self) -> Result<String> {
        Ok(self.manifest()?.nixpkgs().to_string())
    }

    /// The hosts a tree-relative `src` is placed on. Pure in the declaration
    /// and the path, so it answers for a file being sealed for the first time
    /// — before any lock has walked it.
    pub fn audience(&self, src: &str) -> Result<BTreeSet<Name>> {
        let manifest = self.manifest()?;
        Ok(manifest
            .nixos
            .hosts
            .iter()
            .filter(|(_, declared)| declared.places(Path::new(src)))
            .map(|(host, _)| host.clone())
            .collect())
    }

    /// The cluster's declaration. The crate's one reader of it.
    pub(crate) fn manifest(&self) -> Result<Manifest> {
        Manifest::read(&self.dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The layout is one spelling: a cluster commits a blob at
    /// `clusters/<name>/secrets/<hash>`, which the lock's hashes address and
    /// the builder ingests from.
    #[test]
    fn a_blob_is_committed_under_its_clusters_secrets() {
        let repo = tempfile::tempdir().expect("tempdir");
        let dir = repo.path().join("clusters/dev");
        std::fs::create_dir_all(&dir).expect("the cluster directory");
        std::fs::write(dir.join(MANIFEST), "").expect("the declaration");
        let cluster = Cluster::open(&dir).expect("the cluster");
        let hash = Hash::of(b"a sealed blob");
        assert!(
            cluster
                .secret_path(hash)
                .ends_with(format!("clusters/dev/secrets/{hash}")),
            "{}",
            cluster.secret_path(hash).display()
        );
    }
}
