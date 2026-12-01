//! [`Settings`]: what every verb reads its cluster from: the infrastructure directory, found from
//! `-C` or the current directory as git finds its root; the cluster, `--cluster` or the one
//! declared or chosen at a terminal; and the root seed, `--seed` or its environment variable, by
//! default `belmont/seed` below the user's configuration directory.
//!
//! A declaring verb reads the infrastructure directory ([`Settings::declaration`]). A reaching
//! verb reads the cluster's name and pinned identity alone ([`Settings::source`]): from the
//! infrastructure directory it runs in, else from this machine's membership, which each host's
//! system installs at [`MEMBERSHIP`].

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use declaration::{CLUSTERS, Declaration, LOCK, Lock, MEMBERSHIP, Membership};
use identity::{Name, Root, Seed};
use provision::SERVICES;

use crate::terminal;

/// Where `belmont` finds the declaration and the root seed.
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
pub(crate) struct Settings {
    /// Run as if started in DIR
    #[arg(short = 'C', long, global = true, value_name = "DIR")]
    pub(crate) directory: Option<PathBuf>,
    /// Cluster, when the directory declares several
    #[arg(long, global = true, value_name = "NAME")]
    pub(crate) cluster: Option<Name>,
    /// Root seed [env: BELMONT_SEED] [default: ~/.config/belmont/seed]
    #[arg(
        long,
        global = true,
        env = "BELMONT_SEED",
        hide_env = true,
        value_name = "PATH"
    )]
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
        let start = self.start(Path::new("."))?;
        nearest(&start).ok_or_else(|| outside(&start))
    }

    /// Returns where a reaching verb finds its cluster: the infrastructure directory and the
    /// cluster [`Settings::cluster`] finds in it, when the verb runs in one or `-C` names one;
    /// else this machine's membership at [`MEMBERSHIP`], which `--cluster` may only name.
    ///
    /// # Errors
    ///
    /// `-C` naming no infrastructure directory, neither an infrastructure directory nor a
    /// membership, `--cluster` naming another cluster than this machine's, and each error of
    /// [`Settings::cluster`] and [`Membership::read`].
    pub(crate) fn source(&self) -> Result<Source> {
        self.source_from(Path::new("."), Path::new(MEMBERSHIP))
    }

    /// Returns the [`Source`] of [`Settings::source`], for the current directory `current` and
    /// the membership at `membership`.
    fn source_from(&self, current: &Path, membership: &Path) -> Result<Source> {
        let start = self.start(current)?;
        if let Some(infrastructure) = nearest(&start) {
            let (name, dir) = self.cluster(&infrastructure)?;
            return Ok(Source::Directory {
                infrastructure,
                name,
                dir,
            });
        }
        if self.directory.is_some() {
            return Err(outside(&start));
        }
        let membership = Membership::read(membership)?.context(
            "infrastructure directory not found, and this machine belongs to no cluster",
        )?;
        if let Some(cluster) = &self.cluster
            && cluster != membership.name()
        {
            bail!(
                "unknown cluster `{cluster}`: this machine belongs to `{}`",
                membership.name()
            );
        }
        Ok(Source::Membership(membership))
    }

    /// Returns the absolute directory the infrastructure directory is found from: `-C`'s, else
    /// `current`.
    fn start(&self, current: &Path) -> Result<PathBuf> {
        let directory = self.directory.as_deref().unwrap_or(current);
        std::path::absolute(directory)
            .with_context(|| format!("failed to resolve `{}`", directory.display()))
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
                    "unknown cluster `{cluster}`: `{}` is not a directory",
                    dir.display()
                );
            }
            return Ok(Some((cluster.clone(), dir)));
        }
        let entries = match fs_err::read_dir(&clusters) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            entries => {
                entries.with_context(|| format!("failed to read `{}`", clusters.display()))?
            }
        };
        let mut declared = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let name: Name = name.parse().with_context(|| {
                    format!(
                        "failed to read the cluster name at `{}`",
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
                "no cluster declared in `{}`; add `{CLUSTERS}/<NAME>/cluster.toml`",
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
                    "root seed path not found: no home directory; pass `--seed` or set \
                     `BELMONT_SEED`"
                )
            })
    }

    /// Reads the root seed. A seed missing at its path is refused with the command that creates
    /// one: only `belmont seed` writes a seed.
    pub(crate) fn root(&self) -> Result<Seed<Root>> {
        let path = self.seed()?;
        Seed::<Root>::read(&path).map_err(|error| match error {
            identity::Error::Io(error) if error.kind() == io::ErrorKind::NotFound => anyhow!(
                "no root seed at `{}`; create one with `belmont seed`",
                path.display()
            ),
            error => anyhow::Error::from(error).context(format!(
                "failed to read the root seed at `{}`",
                path.display()
            )),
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

/// Where a reaching verb finds its cluster, as [`Settings::source`] returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    /// The infrastructure directory, and the name and directory of the cluster it declares.
    Directory {
        infrastructure: PathBuf,
        name: Name,
        dir: PathBuf,
    },
    /// This machine's membership.
    Membership(Membership),
}

impl Source {
    /// Returns the cluster's name and pinned identity: the cluster directory's name and its
    /// `cluster.lock`, or this machine's membership.
    ///
    /// # Errors
    ///
    /// The cluster directory holding no `cluster.lock`, and the lock failing to read.
    pub(crate) fn membership(&self) -> Result<Membership> {
        match self {
            Source::Directory { name, dir, .. } => {
                let lock = Lock::read(dir)?.with_context(|| {
                    format!(
                        "lock file `{}` not found; write it with `belmont plan`",
                        dir.join(LOCK).display()
                    )
                })?;
                Ok(Membership::new(name.clone(), lock.cluster().clone()))
            }
            Source::Membership(membership) => Ok(membership.clone()),
        }
    }
}

/// Returns the nearest of `start` and its ancestors that holds `clusters/` or `services/`.
fn nearest(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(CLUSTERS).is_dir() || dir.join(SERVICES).is_dir())
        .map(Path::to_owned)
}

/// Returns the refusal of `start`, which no infrastructure directory holds.
fn outside(start: &Path) -> anyhow::Error {
    anyhow!(
        "infrastructure directory not found: no {CLUSTERS}/ or {SERVICES}/ in `{}` or a parent",
        start.display()
    )
}

/// Opens the declaration of the cluster at `dir` under `root`, writing `cluster.lock` when it
/// changed.
pub(crate) fn open(dir: &Path, root: &Seed<Root>) -> Result<Declaration> {
    Declaration::open(dir, root)
        .with_context(|| format!("failed to read the declaration in `{}`", dir.display()))
}

/// Returns the cluster chosen at a terminal among `several`, listed by number.
///
/// # Errors
///
/// No terminal to choose at, and an answer that is neither a listed number nor a listed name.
fn choose(several: &[Name]) -> Result<Name> {
    let listed: Vec<String> = several.iter().map(|name| format!("`{name}`")).collect();
    let refused = || {
        anyhow!(
            "several clusters declared ({}); choose one with `--cluster`",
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
            "invalid answer `{answer}`: expected a number from 1 to {} or a cluster name",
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
                "several clusters declared (`dev`, `prod`); choose one with `--cluster`"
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
                "infrastructure directory not found: no clusters/ or services/ in `{}` or a parent",
                outside.path().display()
            )
        );
    }

    /// A membership of the cluster `dev`.
    const MEMBERSHIP_OF_DEV: &str = r#"name = "dev"

[cluster]
id = "208de09e6948c8f7d7bfe39eec074c41ccb4e248aead2e7b68c5a4923bb4d80b"
log = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716"
"#;

    // A reaching verb finds its cluster in the infrastructure directory it runs in, even on a
    // machine that belongs to a cluster; outside one, by the machine's membership, which
    // `--cluster` may only name; with neither, the refusal says both. `-C` names an
    // infrastructure directory.
    #[test]
    fn reaching_verbs_find_the_directory_then_the_membership() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let dir = infrastructure.path();
        let cluster = dir.join("clusters/dev");
        fs_err::create_dir_all(cluster.join("hosts")).expect("a cluster");
        let machine = tempfile::tempdir().expect("a directory");
        let membership = machine.path().join("cluster.toml");
        fs_err::write(&membership, MEMBERSHIP_OF_DEV).expect("a membership");
        let none = machine.path().join("none.toml");
        let outside = tempfile::tempdir().expect("a directory");

        let found = settings(None)
            .source_from(&cluster.join("hosts"), &membership)
            .expect("the directory");
        let name: Name = "dev".parse().expect("a name");
        assert_eq!(
            found,
            Source::Directory {
                infrastructure: dir.to_owned(),
                name: name.clone(),
                dir: cluster.clone(),
            }
        );
        let refused = found.membership().expect_err("no cluster.lock");
        assert!(
            refused.to_string().contains("write it with `belmont plan`"),
            "{refused}"
        );

        let found = settings(None)
            .source_from(outside.path(), &membership)
            .expect("the membership");
        let read = Membership::read(&membership).expect("a membership");
        assert_eq!(found, Source::Membership(read.clone().expect("a file")));
        assert_eq!(
            found.membership().expect("the membership"),
            read.expect("a file")
        );
        assert!(matches!(
            settings(Some("dev")).source_from(outside.path(), &membership),
            Ok(Source::Membership(_))
        ));
        let refused = settings(Some("prod"))
            .source_from(outside.path(), &membership)
            .expect_err("another cluster");
        assert_eq!(
            refused.to_string(),
            "unknown cluster `prod`: this machine belongs to `dev`"
        );

        let refused = settings(None)
            .source_from(outside.path(), &none)
            .expect_err("neither");
        assert_eq!(
            refused.to_string(),
            "infrastructure directory not found, and this machine belongs to no cluster"
        );
        let named = Settings {
            directory: Some(outside.path().to_owned()),
            ..settings(None)
        };
        let refused = named.source_from(dir, &membership).expect_err("-C outside");
        assert!(
            refused
                .to_string()
                .starts_with("infrastructure directory not found: ")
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
                "no root seed at `{}`; create one with `belmont seed`",
                path.display()
            )
        );
        assert!(!path.exists());
    }
}
