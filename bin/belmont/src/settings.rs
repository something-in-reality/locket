//! [`Settings`]: what every verb reads its cluster from: the infrastructure directory, found from
//! `-C` or the current directory as git finds its root; the cluster, `--cluster` or the one
//! declared or chosen at a terminal; and the root seed, `--seed` or its environment variable, by
//! default `belmont/seed` below the user's configuration directory.

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use declaration::{CLUSTERS, Declaration};
use identity::{Name, Root, Seed};
use provision::SERVICES;

use crate::terminal;

/// Where `belmont` finds the declaration and the root seed.
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
pub(crate) struct Settings {
    /// Run as if started in DIR
    #[arg(short = 'C', long, global = true, value_name = "DIR")]
    pub(crate) directory: Option<PathBuf>,
    /// The cluster, when the infrastructure directory declares several
    #[arg(long, global = true, value_name = "NAME")]
    pub(crate) cluster: Option<Name>,
    /// The root seed's file [default: $XDG_CONFIG_HOME/belmont/seed, else ~/.config/belmont/seed]
    #[arg(long, global = true, env = "BELMONT_SEED", value_name = "PATH")]
    pub(crate) seed: Option<PathBuf>,
}

impl Settings {
    /// Returns the infrastructure directory: the nearest of `-C`'s directory, else the current
    /// directory, and its ancestors that holds `clusters/` or `services/`.
    ///
    /// # Errors
    ///
    /// The current directory failing to read, and no such directory.
    pub(crate) fn infrastructure(&self) -> Result<PathBuf> {
        let directory = self.directory.as_deref().unwrap_or(Path::new("."));
        let start = std::path::absolute(directory)
            .with_context(|| format!("reading {}", directory.display()))?;
        start
            .ancestors()
            .find(|dir| dir.join(CLUSTERS).is_dir() || dir.join(SERVICES).is_dir())
            .map(Path::to_owned)
            .ok_or_else(|| {
                anyhow!(
                    "not in an infrastructure directory: no {CLUSTERS}/ or {SERVICES}/ in {} or \
                     any parent directory",
                    start.display()
                )
            })
    }

    /// Returns the cluster's name and directory, `<infrastructure>/clusters/<name>`: the one
    /// `--cluster` names, the one declared, or the one chosen at a terminal among several;
    /// `None` when `clusters/` is absent or holds no cluster.
    ///
    /// # Errors
    ///
    /// `--cluster` naming no directory, `clusters/` failing to read, a cluster's name breaking the
    /// grammar of a name, and several clusters with none named or chosen.
    pub(crate) fn declared(&self, infrastructure: &Path) -> Result<Option<(Name, PathBuf)>> {
        let clusters = infrastructure.join(CLUSTERS);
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
            entries => entries.with_context(|| format!("reading {}", clusters.display()))?,
        };
        let mut declared = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let name: Name = name.parse().with_context(|| {
                    format!(
                        "reading the name of the cluster at {}",
                        entry.path().display()
                    )
                })?;
                declared.push(name);
            }
        }
        declared.sort();
        let chosen = match declared.as_slice() {
            [] => return Ok(None),
            [cluster] => cluster.clone(),
            several => choose(several)?,
        };
        let dir = clusters.join(chosen.as_str());
        Ok(Some((chosen, dir)))
    }

    /// Returns the cluster's name and directory, as [`Settings::declared`] finds them.
    ///
    /// # Errors
    ///
    /// No cluster declared, as well as each error of [`Settings::declared`].
    pub(crate) fn cluster(&self, infrastructure: &Path) -> Result<(Name, PathBuf)> {
        self.declared(infrastructure)?.ok_or_else(|| {
            anyhow!(
                "the infrastructure directory {} declares no cluster in {CLUSTERS}/",
                infrastructure.display()
            )
        })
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

    /// Returns the infrastructure directory and the cluster's declaration under `root`, writing
    /// `cluster.lock` when it changed.
    pub(crate) fn declaration(&self, root: &Seed<Root>) -> Result<(PathBuf, Declaration)> {
        let infrastructure = self.infrastructure()?;
        let (_, dir) = self.cluster(&infrastructure)?;
        Ok((infrastructure, open(&dir, root)?))
    }
}

/// Opens the declaration of the cluster at `dir` under `root`, writing `cluster.lock` when it
/// changed.
pub(crate) fn open(dir: &Path, root: &Seed<Root>) -> Result<Declaration> {
    Declaration::open(dir, root).with_context(|| format!("reading {}", dir.display()))
}

/// Returns the cluster chosen at a terminal among `several`, listed by number.
///
/// # Errors
///
/// No terminal to choose at, and an answer that is neither a listed number nor a listed name.
fn choose(several: &[Name]) -> Result<Name> {
    let listed: Vec<String> = several.iter().map(ToString::to_string).collect();
    let refused = || {
        anyhow!(
            "the infrastructure directory declares the clusters {}; name one with --cluster",
            listed.join(", ")
        )
    };
    if !terminal::is_terminal() {
        return Err(refused());
    }
    for (number, cluster) in several.iter().enumerate() {
        eprintln!("{:>3}  {cluster}", number + 1);
    }
    let answer = terminal::line(&format!("cluster [1-{}]:", several.len()))?;
    let chosen = answer
        .parse::<usize>()
        .ok()
        .and_then(|number| several.get(number.checked_sub(1)?))
        .or_else(|| several.iter().find(|cluster| cluster.as_str() == answer));
    chosen.cloned().with_context(|| {
        format!(
            "expected a number from 1 to {} or a cluster's name, found `{answer}`",
            several.len()
        )
    })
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

    fn settings(cluster: Option<&str>) -> Settings {
        Settings {
            directory: None,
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

    // One cluster needs no name; several need `--cluster`, refused without a terminal by naming
    // the flag and the clusters.
    #[test]
    fn one_cluster_needs_no_name_and_several_need_one() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dir = infrastructure.path();
        let clusters = dir.join(CLUSTERS);
        assert!(
            settings(None)
                .declared(dir)
                .expect("no clusters/")
                .is_none()
        );
        fs_err::create_dir_all(&clusters).expect("clusters/");
        assert!(settings(None).declared(dir).expect("no cluster").is_none());
        assert!(settings(None).cluster(dir).is_err());
        fs_err::create_dir_all(clusters.join("dev")).expect("a cluster");
        let (name, found) = settings(None).cluster(dir).expect("one cluster");
        assert_eq!((name.as_str(), found), ("dev", clusters.join("dev")));

        fs_err::create_dir_all(clusters.join("prod")).expect("a cluster");
        if !terminal::is_terminal() {
            let refused = settings(None).cluster(dir).expect_err("two clusters");
            assert_eq!(
                refused.to_string(),
                "the infrastructure directory declares the clusters dev, prod; name one with \
                 --cluster"
            );
        }
        let (name, found) = settings(Some("prod"))
            .cluster(dir)
            .expect("a named cluster");
        assert_eq!((name.as_str(), found), ("prod", clusters.join("prod")));
        assert!(settings(Some("test")).cluster(dir).is_err());
    }

    // The infrastructure directory is the nearest of `-C`'s directory and its ancestors that
    // holds `clusters/` or `services/`; outside one, the refusal names the directory.
    #[test]
    fn infrastructure_directory_is_found_upward() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dir = infrastructure.path();
        let nested = dir.join("clusters/dev/hosts");
        fs_err::create_dir_all(&nested).expect("a nested directory");
        let from = |directory: &Path| Settings {
            directory: Some(directory.to_owned()),
            ..settings(None)
        };
        assert_eq!(from(&nested).infrastructure().expect("found"), dir);
        let outside = tempfile::tempdir().expect("a directory");
        let refused = from(outside.path()).infrastructure().expect_err("outside");
        assert_eq!(
            refused.to_string(),
            format!(
                "not in an infrastructure directory: no clusters/ or services/ in {} or any \
                 parent directory",
                outside.path().display()
            )
        );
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
            seed: Some(path.clone()),
            ..settings(None)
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
