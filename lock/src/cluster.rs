//! The cluster directory: `<repo>/clusters/<name>`, what every verb takes. One
//! path names the cluster and locates the data repo around it, and opening it
//! is where that reading is held — once, for the whole crate.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use identity::Name;

use crate::manifest::Manifest;

/// The file a cluster's lock is written to.
const LOCK: &str = "cluster.lock";
/// The file a cluster's declaration is written in.
pub(crate) const MANIFEST: &str = "cluster.toml";
/// The directory a data repo holds its clusters in.
const CLUSTERS: &str = "clusters";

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
                 --cluster <repo>/{CLUSTERS}/<name>",
                dir.display()
            );
        }
        let name: Name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| {
                anyhow!(
                    "{} has no final path component to name the cluster — pass \
                     --cluster <repo>/{CLUSTERS}/<name>",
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
                 a directory inside the data repo",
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

    /// Where the cluster's lock is written.
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(LOCK)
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
