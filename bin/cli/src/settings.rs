//! [`Settings`]: the three settings the environment names: the infra directory, the root seed and
//! the cluster.

use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Name, Root, Seed};
use lock::CLUSTERS;

/// Where `belmont` finds the declaration and the root seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Settings {
    /// The infra directory: `BELMONT_INFRA`, else the current directory.
    pub(crate) infra: PathBuf,
    /// The root seed's file: `BELMONT_SEED`, else `seed` in belmont's configuration directory.
    pub(crate) seed: PathBuf,
    /// The cluster `BELMONT_CLUSTER` names.
    pub(crate) cluster: Option<Name>,
}

impl Settings {
    /// Reads the settings from the environment.
    pub(crate) fn from_env() -> Result<Settings> {
        let infra = match env::var_os("BELMONT_INFRA") {
            Some(infra) => PathBuf::from(infra),
            None => env::current_dir().context("reading the current directory")?,
        };
        let seed = match env::var_os("BELMONT_SEED") {
            Some(seed) => PathBuf::from(seed),
            None => configuration()?.join("seed"),
        };
        let cluster = env::var("BELMONT_CLUSTER")
            .ok()
            .map(|cluster| {
                cluster
                    .parse()
                    .with_context(|| format!("reading BELMONT_CLUSTER, `{cluster}`"))
            })
            .transpose()?;
        Ok(Settings {
            infra,
            seed,
            cluster,
        })
    }

    /// Returns the cluster's name and directory, `<infra>/clusters/<name>`: the one the infra
    /// directory declares, or the one `BELMONT_CLUSTER` names.
    pub(crate) fn cluster(&self) -> Result<(Name, PathBuf)> {
        let clusters = self.infra.join(CLUSTERS);
        if let Some(cluster) = &self.cluster {
            let dir = clusters.join(cluster.as_str());
            if !dir.is_dir() {
                bail!(
                    "BELMONT_CLUSTER names `{cluster}`, and {} is no directory",
                    dir.display()
                );
            }
            return Ok((cluster.clone(), dir));
        }
        let mut declared = Vec::new();
        for entry in fs_err::read_dir(&clusters).with_context(|| {
            format!(
                "reading the clusters of {}; run belmont in an infra directory, or name one with \
                 BELMONT_INFRA",
                self.infra.display()
            )
        })? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                declared.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        declared.sort();
        match declared.as_slice() {
            [cluster] => {
                let name = cluster.parse().with_context(|| {
                    format!("reading the name of the cluster at {}", clusters.display())
                })?;
                Ok((name, clusters.join(cluster)))
            }
            [] => bail!("{} declares no cluster", clusters.display()),
            several => bail!(
                "{} declares the clusters {}; name one with BELMONT_CLUSTER",
                clusters.display(),
                several.join(", ")
            ),
        }
    }

    /// Reads the root seed.
    pub(crate) fn root(&self) -> Result<Seed<Root>> {
        Seed::<Root>::load(&self.seed).with_context(|| {
            format!(
                "reading the root seed at {}; create one with `belmont seed new`, or name it with \
                 BELMONT_SEED",
                self.seed.display()
            )
        })
    }
}

/// Returns belmont's configuration directory: `$XDG_CONFIG_HOME/belmont`, else
/// `$HOME/.config/belmont`.
fn configuration() -> Result<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|base| Path::new(base).is_absolute())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".config")))
        .context("expected $XDG_CONFIG_HOME or $HOME to locate the root seed, found neither")?;
    Ok(base.join("belmont"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(infra: &Path, cluster: Option<&str>) -> Settings {
        Settings {
            infra: infra.to_owned(),
            seed: infra.join("seed"),
            cluster: cluster.map(|cluster| cluster.parse().expect("a name")),
        }
    }

    #[test]
    fn one_cluster_needs_no_name_and_several_need_one() {
        let infra = tempfile::tempdir().expect("a directory");
        let clusters = infra.path().join(CLUSTERS);
        fs_err::create_dir_all(clusters.join("dev")).expect("a cluster");
        let (name, dir) = settings(infra.path(), None).cluster().expect("one cluster");
        assert_eq!((name.as_str(), dir), ("dev", clusters.join("dev")));

        fs_err::create_dir_all(clusters.join("prod")).expect("a cluster");
        let refused = settings(infra.path(), None)
            .cluster()
            .expect_err("two clusters");
        assert!(refused.to_string().contains("dev, prod"), "{refused}");
        let (name, dir) = settings(infra.path(), Some("prod"))
            .cluster()
            .expect("a named cluster");
        assert_eq!((name.as_str(), dir), ("prod", clusters.join("prod")));
        assert!(settings(infra.path(), Some("test")).cluster().is_err());
    }
}
