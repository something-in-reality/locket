//! [`Settings`]: what every verb reads its cluster from: the infra directory, the root seed and the
//! cluster, each an option or its environment variable. Every verb opens its declaration through
//! [`Settings::declaration`], and a verb that evaluates through [`Settings::flake`].

use std::io;
use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow, bail};
use identity::{Name, Root, Seed};
use lock::{CLUSTERS, Manifest, Update};

use crate::locked;

/// Where `belmont` finds the declaration and the root seed.
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
pub(crate) struct Settings {
    /// The infra directory
    #[arg(
        long,
        global = true,
        env = "BELMONT_INFRA",
        value_name = "path",
        default_value = "."
    )]
    pub(crate) infra: PathBuf,
    /// The root seed's file
    #[arg(long, global = true, env = "BELMONT_SEED", value_name = "path")]
    pub(crate) seed: Option<PathBuf>,
    /// The cluster, when the infra directory declares several
    #[arg(long, global = true, env = "BELMONT_CLUSTER", value_name = "name")]
    pub(crate) cluster: Option<Name>,
}

impl Settings {
    /// Returns the cluster's name and directory, `<infra>/clusters/<name>`: the one the infra
    /// directory declares, or the one `--cluster` names.
    pub(crate) fn cluster(&self) -> Result<(Name, PathBuf)> {
        let clusters = self.infra.join(CLUSTERS);
        if let Some(cluster) = &self.cluster {
            let dir = clusters.join(cluster.as_str());
            if !dir.is_dir() {
                bail!(
                    "--cluster names `{cluster}`, and {} is no directory",
                    dir.display()
                );
            }
            return Ok((cluster.clone(), dir));
        }
        let mut declared = Vec::new();
        for entry in fs_err::read_dir(&clusters).with_context(|| {
            format!(
                "reading the clusters of {}; run belmont in an infra directory, or name one with \
                 --infra or BELMONT_INFRA",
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
                "{} declares the clusters {}; name one with --cluster or BELMONT_CLUSTER",
                clusters.display(),
                several.join(", ")
            ),
        }
    }

    /// Returns the root seed's path.
    pub(crate) fn seed(&self) -> Result<&PathBuf> {
        self.seed.as_ref().ok_or_else(|| {
            anyhow!(
                "expected the root seed's path, found none; name it with --seed or BELMONT_SEED, \
                 and create a seed there with `belmont seed new`"
            )
        })
    }

    /// Reads the root seed. A seed missing at its path is refused with the command that creates
    /// one: only `belmont seed new` writes a seed.
    pub(crate) fn root(&self) -> Result<Seed<Root>> {
        let path = self.seed()?;
        Seed::<Root>::load(path).map_err(|error| match error {
            identity::Error::Io(error) if error.kind() == io::ErrorKind::NotFound => anyhow!(
                "no root seed at {}; create one with `belmont seed new`",
                path.display()
            ),
            error => anyhow::Error::from(error)
                .context(format!("reading the root seed at {}", path.display())),
        })
    }

    /// Opens the cluster's declaration under `root`, writing `cluster.lock` when it changed.
    pub(crate) fn declaration(&self, root: &Seed<Root>) -> Result<lock::Declaration> {
        let manifest = self.manifest()?;
        self.lock(manifest, root)
    }

    /// Opens the cluster's declaration under `root` with its flake locked, as a verb that
    /// evaluates it does: derives `flake.nix` with this belmont as its belmont, has nix lock it,
    /// locking again the inputs `update` names, and opens the declaration.
    pub(crate) async fn flake(
        &self,
        root: &Seed<Root>,
        update: &Update,
    ) -> Result<lock::Declaration> {
        let mut manifest = self.manifest()?;
        let reference = manifest.belmont();
        let belmont = locked::belmont(reference).ok_or_else(|| {
            anyhow!(
                "this belmont was built outside belmont's flake, so it has no locked reference \
                 for the cluster's flake; build it with `nix build {reference}#belmont`"
            )
        })?;
        manifest
            .flake(&belmont, update)
            .await
            .context("locking the cluster's flake")?;
        self.lock(manifest, root)
    }

    /// Reads `cluster.toml` of the cluster.
    fn manifest(&self) -> Result<Manifest> {
        let (_, dir) = self.cluster()?;
        Manifest::open(&dir).with_context(|| format!("reading {}", dir.display()))
    }

    /// Opens `manifest`'s declaration under `root`.
    fn lock(&self, manifest: Manifest, root: &Seed<Root>) -> Result<lock::Declaration> {
        let (_, dir) = self.cluster()?;
        manifest
            .lock(root)
            .with_context(|| format!("resolving {}", dir.display()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;

    use super::*;

    fn settings(infra: &Path, cluster: Option<&str>) -> Settings {
        Settings {
            infra: infra.to_owned(),
            seed: None,
            cluster: cluster.map(|cluster| cluster.parse().expect("a name")),
        }
    }

    /// The settings alone, as a command line.
    #[derive(Debug, Parser)]
    struct Line {
        #[command(flatten)]
        settings: Settings,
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

    // The seed is named by `--seed` or by its variable, the option first; without either, a verb
    // that reads it names both. The test reads the variable from `HOME`, which the process holds.
    #[test]
    fn seed_is_named_by_its_option_or_its_variable() {
        let parse = |line: &[&str], variable: &'static str| {
            let command = <Line as clap::CommandFactory>::command()
                .mut_arg("seed", |seed| seed.env(variable));
            let matches = command
                .try_get_matches_from(std::iter::once("belmont").chain(line.iter().copied()))
                .expect("the line parses");
            <Line as clap::FromArgMatches>::from_arg_matches(&matches)
                .expect("the settings")
                .settings
        };
        let home = std::env::home_dir().expect("HOME");
        let named = parse(&["--seed", "/from/option"], "HOME");
        assert_eq!(named.seed, Some(PathBuf::from("/from/option")));
        assert_eq!(parse(&[], "HOME").seed, Some(home));
        let unnamed = parse(&[], "BELMONT_SEED_IN_NO_ENVIRONMENT");
        assert_eq!(unnamed.seed, None);
        let refused = unnamed.root().expect_err("no seed");
        assert_eq!(
            refused.to_string(),
            "expected the root seed's path, found none; name it with --seed or BELMONT_SEED, and \
             create a seed there with `belmont seed new`"
        );
    }

    // A seed missing at its path is refused with the command that creates one, and nothing is
    // written there.
    #[test]
    fn missing_seed_names_seed_new_and_creates_none() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("root.seed");
        let settings = Settings {
            infra: dir.path().to_owned(),
            seed: Some(path.clone()),
            cluster: None,
        };
        let refused = settings.root().expect_err("no seed");
        assert_eq!(
            refused.to_string(),
            format!(
                "no root seed at {}; create one with `belmont seed new`",
                path.display()
            )
        );
        assert!(!path.exists());
    }
}
