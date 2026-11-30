//! [`Config`]: what nix on this machine builds for, as `nix config show` and the machines its
//! `builders` setting names state it.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::command::{nix, run};
use crate::error::{Error, Result};
use crate::platform::Platform;

/// The platforms nix on this machine builds for: its own `system`, its `extra-platforms`, and the
/// systems of each machine its `builders` setting names, each a [`Platform`] belmont names.
///
/// # Examples
///
/// ```no_run
/// use nix::{Config, Platform};
///
/// # async fn linux() -> nix::Result<()> {
/// if !Config::show().await?.builds(Platform::Aarch64Linux) {
///     println!("no builder for aarch64-linux");
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    platforms: BTreeSet<Platform>,
}

/// What `nix config show --json` prints of the settings [`Config`] reads.
#[derive(Deserialize)]
struct Shown {
    system: Setting<String>,
    #[serde(rename = "extra-platforms")]
    extra_platforms: Setting<Vec<String>>,
    builders: Setting<String>,
}

/// One setting as `nix config show --json` prints it.
#[derive(Deserialize)]
struct Setting<T> {
    value: T,
}

impl Config {
    /// Reads nix's settings with `nix config show`, and each machines file its `builders` setting
    /// names.
    ///
    /// # Errors
    ///
    /// [`Error::Io`], [`Error::Exit`] and [`Error::Json`] when nix fails, and [`Error::Machines`]
    /// when a machines file exists and fails to read.
    pub async fn show() -> Result<Config> {
        let shown: Shown = run(nix().args(["config", "show", "--json"]), &[])
            .await?
            .json()?;
        let system = shown.system.value;
        let platforms = builders(&shown.builders.value, &system, &machines)?
            .into_iter()
            .chain(shown.extra_platforms.value)
            .chain([system])
            .filter_map(|platform| platform.parse().ok())
            .collect();
        Ok(Config { platforms })
    }

    /// Returns whether nix on this machine builds for `platform`, itself or on a builder.
    #[must_use]
    pub fn builds(&self, platform: Platform) -> bool {
        self.platforms.contains(&platform)
    }
}

/// Reads the machines file at `path`, which reads as empty when absent, as nix reads it.
fn machines(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(source) => Err(Error::Machines {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Returns the systems of the machines `text` names, in nix's `builders` syntax: entries
/// separated by newlines or `;`, each cut at `#`, an entry `@<path>` the entries of the file
/// `read` reads at `path`, and otherwise whitespace-separated fields whose second is the
/// machine's systems, separated by commas, or `system` when absent or `-`.
fn builders(
    text: &str,
    system: &str,
    read: &dyn Fn(&Path) -> Result<String>,
) -> Result<BTreeSet<String>> {
    let mut systems = BTreeSet::new();
    for entry in text.split(['\n', ';']) {
        let entry = entry.split('#').next().unwrap_or_default().trim();
        if let Some(path) = entry.strip_prefix('@') {
            let path = PathBuf::from(path.trim());
            systems.extend(builders(&read(&path)?, system, read)?);
            continue;
        }
        let mut fields = entry.split_whitespace();
        if fields.next().is_none() {
            continue;
        }
        match fields.next() {
            None | Some("-") => {
                systems.insert(system.to_owned());
            }
            Some(named) => systems.extend(named.split(',').map(str::to_owned)),
        }
    }
    Ok(systems)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each machine's systems count, from the setting and from each file it names; a machine
    // naming none builds the local system, and comments and empty entries name nothing.
    #[test]
    fn builders_name_each_machines_systems() {
        let read = |path: &Path| -> Result<String> {
            Ok(match path.to_str() {
                Some("/etc/nix/machines") => String::from(
                    "# the linux builder\n\
                     ssh-ng://builder@linux-builder aarch64-linux,x86_64-linux /etc/nix/key 4\n",
                ),
                _ => String::new(),
            })
        };
        let systems = builders(
            "@/etc/nix/machines; ssh://mac - ; ssh://other riscv64-linux # a board\n\n@/absent",
            "aarch64-darwin",
            &read,
        )
        .expect("the machines");
        let expected = [
            "aarch64-darwin",
            "aarch64-linux",
            "riscv64-linux",
            "x86_64-linux",
        ];
        assert_eq!(systems, BTreeSet::from(expected.map(String::from)));
        assert!(
            builders("", "aarch64-darwin", &read)
                .expect("no machines")
                .is_empty()
        );
    }

    // A machine with one field, its address, builds the local system.
    #[test]
    fn machine_without_systems_builds_the_local_one() {
        let read = |_: &Path| -> Result<String> { Ok(String::new()) };
        let systems = builders("ssh://mac", "aarch64-darwin", &read).expect("the machines");
        assert_eq!(systems, BTreeSet::from([String::from("aarch64-darwin")]));
    }
}
