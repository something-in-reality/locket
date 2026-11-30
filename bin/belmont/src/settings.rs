//! [`Settings`]: what every verb reads its cluster from: the infra directory, the root seed and the
//! cluster, each an option or its environment variable, the seed by default `belmont/seed` below
//! the user's configuration directory. Every verb opens its declaration through
//! [`Settings::declaration`].

use std::io;
use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow, bail};
use declaration::CLUSTERS;
use identity::{Name, Root, Seed};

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
    /// The root seed's file [default: $XDG_CONFIG_HOME/belmont/seed, else ~/.config/belmont/seed]
    #[arg(long, global = true, env = "BELMONT_SEED", value_name = "path")]
    pub(crate) seed: Option<PathBuf>,
    /// The cluster, when the infra directory declares several
    #[arg(long, global = true, env = "BELMONT_CLUSTER", value_name = "name")]
    pub(crate) cluster: Option<Name>,
}

impl Settings {
    /// Returns the cluster's name and directory, `<infra>/clusters/<name>`: the one the infra
    /// directory declares, or the one `--cluster` names.
    ///
    /// # Errors
    ///
    /// No cluster declared, as well as each error of [`Settings::declared`].
    pub(crate) fn cluster(&self) -> Result<(Name, PathBuf)> {
        self.declared()?.ok_or_else(|| {
            anyhow!(
                "{} declares no cluster; run belmont in an infra directory, or name one with \
                 --infra or BELMONT_INFRA",
                self.infra.join(CLUSTERS).display()
            )
        })
    }

    /// Returns the cluster's name and directory, `<infra>/clusters/<name>`: the one the infra
    /// directory declares, or the one `--cluster` names; `None` when `clusters/` is absent or
    /// holds no cluster.
    ///
    /// # Errors
    ///
    /// `--cluster` naming no directory, `clusters/` failing to read, a cluster's name breaking the
    /// grammar of a name, and several clusters with none named.
    pub(crate) fn declared(&self) -> Result<Option<(Name, PathBuf)>> {
        let clusters = self.infra.join(CLUSTERS);
        if let Some(cluster) = &self.cluster {
            let dir = clusters.join(cluster.as_str());
            if !dir.is_dir() {
                bail!(
                    "--cluster names `{cluster}`, and {} is no directory",
                    dir.display()
                );
            }
            return Ok(Some((cluster.clone(), dir)));
        }
        let entries = match fs_err::read_dir(&clusters) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            entries => entries
                .with_context(|| format!("reading the clusters of {}", self.infra.display()))?,
        };
        let mut declared = Vec::new();
        for entry in entries {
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
                Ok(Some((name, clusters.join(cluster))))
            }
            [] => Ok(None),
            several => bail!(
                "{} declares the clusters {}; name one with --cluster or BELMONT_CLUSTER",
                clusters.display(),
                several.join(", ")
            ),
        }
    }

    /// Returns the root seed's path: `--seed` or `BELMONT_SEED`, else [`SEED`] below the user's
    /// configuration directory.
    pub(crate) fn seed(&self) -> Result<PathBuf> {
        self.seed
            .clone()
            .or_else(|| {
                configuration(std::env::var_os("XDG_CONFIG_HOME"), std::env::home_dir())
                    .map(|directory| directory.join(SEED))
            })
            .ok_or_else(|| {
                anyhow!(
                    "expected the root seed's path, found no home directory to hold {SEED}; name \
                     it with --seed or BELMONT_SEED"
                )
            })
    }

    /// Reads the root seed. A seed missing at its path is refused with the command that creates
    /// one: only `belmont seed new` writes a seed.
    pub(crate) fn root(&self) -> Result<Seed<Root>> {
        let path = self.seed()?;
        Seed::<Root>::read(&path).map_err(|error| match error {
            identity::Error::Io(error) if error.kind() == io::ErrorKind::NotFound => anyhow!(
                "no root seed at {}; create one with `belmont seed new`",
                path.display()
            ),
            error => anyhow::Error::from(error)
                .context(format!("reading the root seed at {}", path.display())),
        })
    }

    /// Opens the cluster's declaration under `root`, writing `cluster.lock` when it changed.
    pub(crate) fn declaration(&self, root: &Seed<Root>) -> Result<declaration::Declaration> {
        let (_, dir) = self.cluster()?;
        declaration::Declaration::open(&dir, root)
            .with_context(|| format!("reading {}", dir.display()))
    }
}

/// The root seed's path below the user's configuration directory.
const SEED: &str = "belmont/seed";

/// Returns the user's configuration directory by the XDG Base Directory specification, which
/// belmont follows on Linux and macOS alike: `xdg_config_home` when it is absolute, else
/// `.config` below `home`.
fn configuration(
    xdg_config_home: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    xdg_config_home
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .or_else(|| home.map(|home| home.join(".config")))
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
        assert!(
            settings(infra.path(), None)
                .declared()
                .expect("no clusters/")
                .is_none()
        );
        fs_err::create_dir_all(&clusters).expect("clusters/");
        assert!(
            settings(infra.path(), None)
                .declared()
                .expect("no cluster")
                .is_none()
        );
        assert!(settings(infra.path(), None).cluster().is_err());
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

    // The seed is named by `--seed` or by its variable, the option first. The test reads the
    // variable from `HOME`, which the process holds.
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
        assert_eq!(named.seed().expect("a path"), Path::new("/from/option"));
        assert_eq!(parse(&[], "HOME").seed().expect("a path"), home);
        assert_eq!(parse(&[], "BELMONT_SEED_IN_NO_ENVIRONMENT").seed, None);
    }

    // Without `--seed` or `BELMONT_SEED`, the seed is `belmont/seed` below the configuration
    // directory: `XDG_CONFIG_HOME` when it is absolute, else `~/.config`, on either platform.
    #[test]
    fn unnamed_seed_is_below_the_configuration_directory() {
        let home = || Some(PathBuf::from("/home/dyl"));
        assert_eq!(
            configuration(None, home()).map(|directory| directory.join(SEED)),
            Some(PathBuf::from("/home/dyl/.config/belmont/seed"))
        );
        assert_eq!(
            configuration(Some("/xdg".into()), home()),
            Some(PathBuf::from("/xdg"))
        );
        assert_eq!(
            configuration(Some("relative".into()), home()),
            Some(PathBuf::from("/home/dyl/.config"))
        );
        assert_eq!(configuration(None, None), None);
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
