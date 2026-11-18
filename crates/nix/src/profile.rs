//! [`Profile`]: a nix profile, set to a store path with `nix-env`.

use std::path::PathBuf;

use tokio::process::Command;

use crate::command::run;
use crate::error::Result;
use crate::store_path::StorePath;

/// A nix profile: the link at its path and the generations nix keeps beside it, as
/// `/nix/var/nix/profiles/system` is of a NixOS host.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Profile(PathBuf);

impl Profile {
    /// Returns the profile at `path`.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Profile(path.into())
    }

    /// Sets the profile to `store_path` as its newest generation, with
    /// `nix-env --profile <path> --set <store_path>`, as `nixos-rebuild` sets the system profile.
    ///
    /// The child is killed when the returned future is dropped.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) when `nix-env` fails to run, and
    /// [`Error::Exit`](crate::Error::Exit) when it fails.
    pub async fn set(&self, store_path: &StorePath) -> Result<()> {
        #[expect(
            clippy::disallowed_methods,
            reason = "this crate is where every program of nix's is spawned"
        )]
        let mut command = Command::new("nix-env");
        command
            .arg("--profile")
            .arg(&self.0)
            .arg("--set")
            .arg(store_path.to_string());
        run(&mut command, &[]).await?;
        Ok(())
    }
}
