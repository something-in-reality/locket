//! [`System`]: a host's system, NixOS or darwin, by the store path of its toplevel.

use std::fmt;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::derivation::{Derivation, Output};
use crate::error::{Error, Result};
use crate::profile::Profile;
use crate::store_path::{STORE_DIR, StorePath};

/// A host's system, of either class: the store path of its toplevel,
/// `config.system.build.toplevel`, which a switch activates on NixOS and on darwin alike.
///
/// A system comes from its derivation: [`Derivation::build`] returns the one it built, and
/// `From<&Derivation<System>>` the one a derivation names before it is built, as a record carries
/// it. serde reads and writes one in a record, and [`System::from_link`] reads the one a link
/// names, as [`System::CURRENT`] names the system the machine runs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct System(StorePath);

impl System {
    /// The link to the system the machine runs, which activation writes on NixOS and nix-darwin.
    pub const CURRENT: &'static str = "/run/current-system";

    /// The link to the system a NixOS host booted.
    pub const BOOTED: &'static str = "/run/booted-system";

    /// Returns the system the link at `path` resolves to, every link on the way followed as
    /// [`std::fs::canonicalize`] follows it.
    ///
    /// # Errors
    ///
    /// [`Error::Link`] when the link fails to resolve, and [`Error::Value`] when it resolves to
    /// other than a store path.
    pub fn from_link(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let target = std::fs::canonicalize(path).map_err(|source| Error::Link {
            path: path.to_owned(),
            source,
        })?;
        Ok(System(target.to_string_lossy().parse()?))
    }

    /// Returns the toplevel's store path.
    #[must_use]
    pub fn store_path(&self) -> &StorePath {
        &self.0
    }

    /// Returns what a Mac runs as root to switch to this nix-darwin system, as `darwin-rebuild
    /// switch` runs it: the system's own `nix-env` setting the system profile to the system, then
    /// the system's `activate`.
    #[must_use]
    pub fn switch_commands(&self) -> [Command; 2] {
        switch_commands(&self.0.to_string())
    }

    /// Returns [`System::switch_commands`] of every system as sudoers' command specifications:
    /// each toplevel the pattern `/nix/store/*`, and a command of no arguments `""`, which
    /// sudoers reads as those arguments alone.
    #[must_use]
    pub fn sudoers_commands() -> Vec<String> {
        switch_commands(&format!("{STORE_DIR}/*"))
            .iter()
            .map(|command| {
                let words: Vec<_> = std::iter::once(command.get_program())
                    .chain(command.get_args())
                    .map(|word| word.to_string_lossy().into_owned())
                    .collect();
                match command.get_args().len() {
                    0 => format!("{} \"\"", words.join(" ")),
                    _ => words.join(" "),
                }
            })
            .collect()
    }
}

/// Returns the commands that switch a Mac to the toplevel `toplevel`: its `sw/bin/nix-env` setting
/// [`Profile::SYSTEM`] to it, then its `activate`.
fn switch_commands(toplevel: &str) -> [Command; 2] {
    let set = Profile::new(Profile::SYSTEM).set_command_of(
        Path::new(toplevel).join("sw/bin/nix-env"),
        toplevel,
    );
    #[expect(
        clippy::disallowed_methods,
        reason = "builds the command of nix-darwin's `activate`, which this crate owns"
    )]
    let activate = Command::new(Path::new(toplevel).join("activate"));
    [set, activate]
}

impl From<&Derivation<System>> for System {
    /// Returns the system `derivation` builds, which its out path identifies before the build.
    fn from(derivation: &Derivation<System>) -> Self {
        System(derivation.out_path().clone())
    }
}

impl Output for System {
    type Error = Error;

    /// Returns the system nix built from `derivation`.
    fn from_derivation(derivation: &Derivation<Self>) -> Result<Self> {
        Ok(System::from(derivation))
    }
}

impl fmt::Display for System {
    /// Writes the toplevel's store path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The sudoers commands are the switch's commands with the toplevel's store path as the
    // pattern `/nix/store/*`: sudoers permits exactly what a switch runs.
    #[test]
    fn sudoers_commands_are_the_switchs() {
        let toplevel = "/nix/store/00000000000000000000000000000000-darwin-system-26.11";
        let system = System(toplevel.parse().expect("a store path"));
        let ran: Vec<String> = system
            .switch_commands()
            .iter()
            .map(|command| {
                std::iter::once(command.get_program())
                    .chain(command.get_args())
                    .map(|word| word.to_string_lossy().replace(toplevel, "/nix/store/*"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(
            ran,
            [
                "/nix/store/*/sw/bin/nix-env --profile /nix/var/nix/profiles/system --set \
                 /nix/store/*",
                "/nix/store/*/activate",
            ]
        );
        assert_eq!(
            System::sudoers_commands(),
            [ran[0].clone(), format!("{} \"\"", ran[1])]
        );
    }

    #[test]
    fn link_names_the_system_it_resolves_to() {
        let held = std::fs::read_dir("/nix/store")
            .expect("this machine's store")
            .map(|entry| entry.expect("an entry").path())
            .find(|path| path.to_string_lossy().parse::<StorePath>().is_ok())
            .expect("a store path");
        let directory = tempfile::tempdir().expect("a temporary directory");
        let link = directory.path().join("current-system");
        std::os::unix::fs::symlink(&held, &link).expect("a link");
        let system = System::from_link(&link).expect("a system");
        assert_eq!(std::path::PathBuf::from(system.store_path()), held);
        let dangling = directory.path().join("dangling");
        std::os::unix::fs::symlink(
            "/nix/store/00000000000000000000000000000000-absent",
            &dangling,
        )
        .expect("a link");
        let refused = System::from_link(&dangling);
        assert!(matches!(refused, Err(Error::Link { .. })), "{refused:?}");
        let file = directory.path().join("file");
        std::fs::write(&file, "").expect("a file");
        let elsewhere = System::from_link(&file);
        assert!(
            matches!(elsewhere, Err(Error::Value { .. })),
            "{elsewhere:?}"
        );
    }
}
