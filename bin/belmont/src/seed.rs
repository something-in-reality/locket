//! The root seed's creation: `belmont seed`, which creates it at the seed's path, and [`root`],
//! which `belmont apply` reads it through, creating it for a cluster yet to be locked.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Name, Root, Seed};

use crate::settings::Settings;

/// Creates the root seed at the seed's path, refusing a file already there.
pub(crate) fn run(settings: &Settings) -> Result<()> {
    let path = settings.seed()?;
    create(&path)?;
    eprintln!(
        "created the root seed at {}; back it up: every key derives from it",
        path.display()
    );
    Ok(())
}

/// Creates a root seed at `path`, and the directories above it, refusing a file already there.
pub(crate) fn create(path: &Path) -> Result<Seed<Root>> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs_err::create_dir_all(parent)?;
    }
    Seed::<Root>::create_new(path)
        .with_context(|| format!("failed to create the root seed at `{}`", path.display()))
}

/// What a missing root seed of a cluster yet to be locked becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seeding {
    /// The seed is created, as the run that brings the cluster up does.
    Create,
    /// The seed is refused, naming `belmont seed`, as `belmont plan` does.
    Refuse,
}

/// Reads the root seed, or, as `seeding` says, creates it at the seed's path when no seed is
/// there, `declared` names the cluster and its file, and the cluster has no lock of its flake
/// inputs, `clusters/<name>.lock`, which a cluster that has run holds.
///
/// # Errors
///
/// The seed's path unnamed, a seed missing where no cluster is declared, beside a
/// lock or under [`Seeding::Refuse`], and the seed failing to read or to write.
pub(crate) fn root(
    settings: &Settings,
    declared: Option<&(Name, PathBuf)>,
    seeding: Seeding,
) -> Result<Seed<Root>> {
    let path = settings.seed()?;
    if path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?
    {
        return settings.root();
    }
    let Some((name, file)) = declared else {
        return settings.root();
    };
    let lock = file.with_extension("lock");
    if lock
        .try_exists()
        .with_context(|| format!("failed to read `{}`", lock.display()))?
    {
        bail!(
            "no root seed at `{}`, but lock file `{}` exists for cluster `{name}`; pass the \
             seed with `--seed`",
            path.display(),
            lock.display()
        );
    }
    if seeding == Seeding::Refuse {
        return settings.root();
    }
    let root = create(&path)?;
    eprintln!(
        "created the root seed at {}; back it up: every key of cluster `{name}` derives from it",
        path.display()
    );
    Ok(root)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn settings(seed: &Path) -> Settings {
        Settings {
            directory: None,
            cluster: None,
            seed: Some(seed.to_owned()),
        }
    }

    /// The cluster `dev` in the declaration `infrastructure`, created.
    fn dev(infrastructure: &Path) -> (Name, PathBuf) {
        let dir = infrastructure.join(declaration::CLUSTERS);
        fs_err::create_dir_all(&dir).expect("the clusters' directory");
        let file = dir.join("dev.toml");
        fs_err::write(&file, "").expect("a cluster");
        ("dev".parse().expect("a name"), file)
    }

    // With neither a seed nor a lock of the cluster's flake, the seed is created; a second read finds it.
    #[test]
    fn first_apply_creates_the_seed() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dev = dev(infrastructure.path());
        let path = infrastructure.path().join("seeds/root.seed");
        let created = root(&settings(&path), Some(&dev), Seeding::Create).expect("a fresh seed");
        assert!(path.exists());
        let read = root(&settings(&path), Some(&dev), Seeding::Refuse).expect("the seed");
        assert_eq!(created.id(), read.id());
    }

    // `plan`, which refuses to create the seed, names its path and `belmont seed`, and
    // writes none.
    #[test]
    fn plan_creates_no_seed() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dev = dev(infrastructure.path());
        let path = infrastructure.path().join("root.seed");
        let refused = root(&settings(&path), Some(&dev), Seeding::Refuse).expect_err("no seed");
        assert_eq!(
            refused.to_string(),
            format!(
                "no root seed at `{}`; create one with `belmont seed`",
                path.display()
            )
        );
        assert!(!path.exists());
    }

    // A lock without its seed is refused, and no seed is written.
    #[test]
    fn locked_cluster_without_its_seed_is_refused() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dev = dev(infrastructure.path());
        fs_err::write(dev.1.with_extension("lock"), "").expect("a lock");
        let path = infrastructure.path().join("root.seed");
        let refused = root(&settings(&path), Some(&dev), Seeding::Create).expect_err("no seed");
        assert!(refused.to_string().contains("--seed"), "{refused}");
        assert!(!path.exists());
    }
}
