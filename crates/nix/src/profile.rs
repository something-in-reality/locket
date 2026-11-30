//! [`Profile`]: a nix profile, set to a store path with `nix-env`.

use std::path::PathBuf;

use tokio::process::Command;

use crate::command::run;
use crate::error::Result;
use crate::store_path::StorePath;

/// A nix profile: the link at its path and the generations nix keeps beside it, as
/// [`Profile::SYSTEM`] is of a NixOS host and of a Mac nix-darwin activates.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Profile(PathBuf);

impl Profile {
    /// The system profile, which the boot loader of a NixOS host and nix-darwin's boot activation
    /// read.
    pub const SYSTEM: &'static str = "/nix/var/nix/profiles/system";

    /// Returns the profile at `path`.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Profile(path.into())
    }

    /// Returns `nix-env --profile <path> --set <store_path>`, which sets the profile to
    /// `store_path` as its newest generation, as `nixos-rebuild` sets the system profile. A caller
    /// that sets a profile with another user's privileges runs its program and arguments under
    /// that user, as `sudo` runs them.
    #[must_use]
    pub fn set_command(&self, store_path: &StorePath) -> std::process::Command {
        #[expect(
            clippy::disallowed_methods,
            reason = "builds the command of `nix-env`, which this crate owns"
        )]
        let mut command = std::process::Command::new("nix-env");
        command
            .arg("--profile")
            .arg(&self.0)
            .arg("--set")
            .arg(store_path.to_string());
        command
    }

    /// Sets the profile to `store_path` as its newest generation: runs
    /// [`Profile::set_command`].
    ///
    /// The child is killed when the returned future is dropped.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) when `nix-env` fails to run, and
    /// [`Error::Exit`](crate::Error::Exit) when it fails.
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
