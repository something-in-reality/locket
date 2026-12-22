//! [`build`]: realising a build that a declaration names, on the host that builds it.

use locket::Topic;
use locket::schema::Transient as _;
use locket::schema::declaration::System;
use locket::schema::nix::{Build, StorePath};

use crate::log::{nix, output};
use crate::store::{missing, paths};
use crate::{Error, Result};

/// Realises `system` with nix, does `after` with its path, and publishes that it is ready for the
/// declaration of `serial`. nix builds what the store lacks, and fetches the dependencies from its
/// own substituters.
///
/// # Errors
///
/// Returns [`Error::Unbuilt`] once it has published why the build failed. Returns
/// [`Error::Uncopied`] if the derivation is not in the store, and each other error that may pass,
/// without publishing.
pub async fn build(
    serial: u64,
    system: &System,
    after: impl AsyncFnOnce(&StorePath) -> Result<()>,
) -> Result<()> {
    let built = async {
        realise(system).await?;
        after(&system.path).await
    };
    let outcome = match built.await {
        Err(error) if error.is_transient() => return Err(error),
        outcome => outcome.map_err(Into::into),
    };
    let build = Build {
        derivation: system.derivation.clone(),
        serial,
        outcome,
    };
    Topic::<Build>::new().set(&build).await?;
    let unbuilt = || Error::Unbuilt(system.path.clone());
    build.outcome.map_err(|_| unbuilt())
}

/// Realises every output of the derivation of `system`, one of which is its path.
async fn realise(system: &System) -> Result<()> {
    let System { path, derivation } = system;
    if !missing(std::slice::from_ref(derivation)).await?.is_empty() {
        return Err(Error::Uncopied(derivation.clone()));
    }
    let outputs = format!("{derivation}^*");
    let command = ["build", "--no-link", "--print-out-paths", &outputs];
    let printed = output(nix(command)).await?;
    if !paths(&printed)?.contains(path) {
        return Err(Error::Unnamed(path.clone()));
    }
    Ok(())
}
