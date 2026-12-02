//! [`System`], a host's NixOS or nix-darwin system.

use std::fmt;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::derivation::{Derivation, Output};
use crate::error::{Error, Result};
use crate::profile::Profile;
use crate::store_path::{STORE_DIR, StorePath};

/// A host's NixOS or nix-darwin system: the store path of its `config.system.build.toplevel`.
///
/// [`Derivation::build`] returns the system it built; `From<&Derivation<System>>` returns the one
/// a derivation names before it is built; [`System::from_link`] reads the one a link names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct System(StorePath);

impl System {
    /// The link to the running system, written by activation on NixOS and nix-darwin.
    pub const CURRENT: &'static str = "/run/current-system";

    /// The link to the system a NixOS host booted.
    pub const BOOTED: &'static str = "/run/booted-system";

    /// Returns the system the link at `path` resolves to, following every link.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the link cannot be resolved, and [`Error::Value`] if it resolves to
    /// other than a store path.
    pub fn from_link(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let target = std::fs::canonicalize(path).map_err(|source| Error::Io {
            action: "resolve link",
            subject: path.display().to_string(),
            source,
        })?;
        Ok(System(target.to_string_lossy().parse()?))
    }

    /// Returns the toplevel's store path.
    #[must_use]
    pub fn store_path(&self) -> &StorePath {
        &self.0
    }

    /// Returns the commands a Mac runs as root to switch to this nix-darwin system, as
    /// `darwin-rebuild switch` does: the system's `nix-env` setting the system profile, then its
    /// `activate`.
    #[must_use]
    pub fn switch_commands(&self) -> [Command; 2] {
        switch_commands(&self.0.to_string())
    }

    /// Returns [`System::switch_commands`] of any system as sudoers command specifications.
    ///
    /// The toplevel is the pattern `/nix/store/*`; a command without arguments ends in `""`, which
    /// sudoers reads as no arguments allowed.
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

/// Returns the commands that switch a Mac to `toplevel`: its `sw/bin/nix-env` setting
/// [`Profile::SYSTEM`], then its `activate`.
fn switch_commands(toplevel: &str) -> [Command; 2] {
    let set = Profile::new(Profile::SYSTEM)
        .set_command_of(Path::new(toplevel).join("sw/bin/nix-env"), toplevel);
    let activate = Command::new(Path::new(toplevel).join("activate"));
    [set, activate]
}

impl From<&Derivation<System>> for System {
    /// Returns the system `derivation` builds, known from its out path before the build.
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

    // sudoers permits exactly the switch's commands, the toplevel as `/nix/store/*`.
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
        assert!(matches!(refused, Err(Error::Io { .. })), "{refused:?}");
        let file = directory.path().join("file");
        std::fs::write(&file, "").expect("a file");
        let elsewhere = System::from_link(&file);
        assert!(
            matches!(elsewhere, Err(Error::Value { .. })),
            "{elsewhere:?}"
        );
    }
}
