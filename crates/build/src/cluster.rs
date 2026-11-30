//! [`Cluster`]: an opened declaration's infra directory in the store, ready to evaluate
//! each host's system and image with the inputs the cluster's flake locks.

use std::fmt::Display;

use lock::{CLUSTERS, Declaration, Host};
use nix::{Daemon, Derivation, Expression, FlakeRef, Output, Platform, System, Tree};

use crate::configuration::Configuration;
use crate::error::Result;
use crate::image::Image;

/// The expression every evaluation runs: the cluster's flake, read from infra's tree, gives its
/// locked inputs, and its belmont composes the host's configuration over infra's tree with them
/// into a system of the host's class, NixOS or darwin.
const COMPOSE: &str = "{ infra, cluster, host }:
  let flake = builtins.getFlake cluster; in
  flake.inputs.belmont.lib.compose (builtins.fromTOML host) (builtins.fetchTree infra) flake.inputs";

/// The attribute of a composed system its toplevel is.
const TOPLEVEL: &str = "config.system.build.toplevel";

/// The attribute of a composed system its disk image is.
const IMAGE: &str = "config.system.build.image";

/// A cluster ready to evaluate: the [`Declaration`] it borrows, and the infra directory it was read
/// from as a tree in the store, pinned by its NAR hash, which holds the cluster's `flake.nix` and
/// `flake.lock` as [`lock::Manifest::flake`] left them.
///
/// Every output evaluates one constant expression: the cluster's belmont's `lib.compose` over a
/// host's configuration, infra's tree and the cluster's locked inputs. Evaluation is pure and
/// refuses import-from-derivation, so each output's store path is a function of the host's
/// configuration, the tree and `flake.lock`, and a change outside a host's imports leaves the
/// host's store paths as they were.
///
/// # Examples
///
/// `belmont apply`: each host's system, evaluated to its derivation.
///
/// ```no_run
/// use build::Cluster;
/// use nix::Daemon;
///
/// # async fn evaluate(declaration: lock::Declaration) -> build::Result<()> {
/// let mut daemon = Daemon::connect().await?;
/// let cluster = Cluster::new(&mut daemon, &declaration).await?;
/// for host in declaration.hosts() {
///     let derivation = cluster.system(host).await?;
///     println!("{} {}", host.name(), derivation.drv_path());
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cluster<'a> {
    declaration: &'a Declaration,
    infra: Tree,
}

impl<'a> Cluster<'a> {
    /// Adds the infra directory `declaration` was read with to the store through `daemon`.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the daemon refuses the directory.
    pub async fn new(daemon: &mut Daemon, declaration: &'a Declaration) -> Result<Self> {
        let infra = Tree::add(daemon, declaration.directory()).await?;
        Ok(Cluster { declaration, infra })
    }

    /// Returns the cluster's declaration.
    #[must_use]
    pub fn declaration(&self) -> &'a Declaration {
        self.declaration
    }

    /// Evaluates `host`'s system, of the host's class, whose toplevel's store path identifies it
    /// before it is built.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn system(&self, host: &Host) -> Result<Derivation<System>> {
        self.compose(&Configuration::host(self.declaration, host), TOPLEVEL)
            .await
    }

    /// Evaluates `host`'s own image: its system's disk, which boots straight into it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub(crate) async fn image(&self, host: &Host) -> Result<Derivation<Image>> {
        self.compose(&Configuration::host(self.declaration, host), IMAGE)
            .await
    }

    /// Evaluates the base image of `platform`: the disk of the system that composes no host,
    /// which a host boots with its credential before it converges.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub(crate) async fn base_image(&self, platform: Platform) -> Result<Derivation<Image>> {
        self.compose(&Configuration::base(self.declaration, platform), IMAGE)
            .await
    }

    /// Evaluates the image a new machine for `host` boots: its own image when
    /// [`Declaration::boots_own_image`] says so, and otherwise the base image of its platform,
    /// which [`Cluster::base_image`] evaluates.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn boot_image(&self, host: &Host) -> Result<Derivation<Image>> {
        if self.declaration.boots_own_image(host) {
            self.image(host).await
        } else {
            self.base_image(host.platform()).await
        }
    }

    /// Returns the reference to the cluster's flake in infra's tree, whose inputs are the ones
    /// every evaluation reads.
    #[must_use]
    pub fn flake(&self) -> FlakeRef {
        FlakeRef::from(&self.infra).dir(&format!("{CLUSTERS}/{}", self.declaration.name()))
    }

    /// Evaluates `attribute` of the system `configuration` composes.
    async fn compose<T: Output>(
        &self,
        configuration: &impl Display,
        attribute: &str,
    ) -> Result<Derivation<T>> {
        let expression = Expression::new(COMPOSE)
            .argstr("infra", FlakeRef::from(&self.infra))
            .argstr("cluster", self.flake())
            .arg_from_stdin("host", configuration.to_string());
        Ok(expression.evaluate(attribute).await?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use identity::{Root, Seed};
    use lock::Manifest;

    use super::*;

    /// lock's fixture directory.
    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../lock/tests/fixture")
    }

    /// The root lock's fixture is authored under: the bytes 0 to 31.
    pub(crate) fn known_root() -> Seed<Root> {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("root.seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs::write(&path, hex).expect("the root seed file");
        Seed::load(&path).expect("the known-answer root")
    }

    /// Opens lock's fixture under the known-answer root.
    pub(crate) fn fixture_declaration() -> Declaration {
        Manifest::open(fixture().join("clusters/dev"))
            .expect("the fixture")
            .lock(&known_root())
            .expect("the fixture")
    }
}
