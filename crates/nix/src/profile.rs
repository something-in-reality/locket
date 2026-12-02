//! [`Profile`], a nix profile.

use std::ffi::OsStr;
use std::path::PathBuf;

use tokio::process::Command;

use crate::command::run;
use crate::error::Result;
use crate::store_path::StorePath;

/// A nix profile: the link at its path and the generations nix keeps beside it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Profile(PathBuf);

impl Profile {
    /// The system profile of NixOS and nix-darwin.
    pub const SYSTEM: &'static str = "/nix/var/nix/profiles/system";

    /// Returns the profile at `path`.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Profile(path.into())
    }

    /// Returns `nix-env --profile <path> --set <store_path>`, which makes `store_path` the
    /// profile's newest generation, as `nixos-rebuild` does.
    ///
    /// A caller may run it with another user's privileges, as through `sudo`.
    #[must_use]
    pub fn set_command(&self, store_path: &StorePath) -> std::process::Command {
        self.set_command_of("nix-env", store_path.to_string())
    }

    /// Returns `<program> --profile <path> --set <target>`, `program` a `nix-env` and `target` a
    /// store path or a sudoers pattern of one.
    pub(crate) fn set_command_of(
        &self,
        program: impl AsRef<OsStr>,
        target: impl AsRef<OsStr>,
    ) -> std::process::Command {
        let mut command = std::process::Command::new(program);
        command
            .arg("--profile")
            .arg(&self.0)
            .arg("--set")
            .arg(target);
        command
    }

    /// Makes `store_path` the profile's newest generation with [`Profile::set_command`].
    ///
    /// The child is killed when the returned future is dropped.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) if `nix-env` cannot run, and
    /// [`Error::Exit`](crate::Error::Exit) if it fails.
    pub async fn set(&self, store_path: &StorePath) -> Result<()> {
        run(&mut Command::from(self.set_command(store_path)), &[]).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The command is `nix-env` setting the profile at its path to the store path.
    #[test]
    fn set_command_is_nix_env_set() {
        let store_path: StorePath = "/nix/store/00000000000000000000000000000000-system"
            .parse()
            .expect("a store path");
        let command = Profile::new(Profile::SYSTEM).set_command(&store_path);
        assert_eq!(command.get_program(), "nix-env");
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(
            arguments,
            [
                "--profile",
                Profile::SYSTEM,
                "--set",
                "/nix/store/00000000000000000000000000000000-system"
            ]
        );
    }
}
