//! [`Cluster`]: an opened declaration's infra directory and its locked flake in the store, ready
//! to evaluate each host's system and image with the inputs the flake locks.

use std::fmt::Display;
use std::path::Path;

use lock::{Declaration, Host};
use nix::{Daemon, Derivation, Expression, FlakeRef, Output, Platform, System, Tree};

use crate::configuration::Configuration;
use crate::error::Result;
use crate::flake::{self, Update};
use crate::image::Image;

/// The expression every evaluation runs: the cluster's flake gives its locked inputs, and its
/// belmont composes the host's configuration over infra's tree with them into a system of the
/// host's class, NixOS or darwin.
const COMPOSE: &str = "{ infra, cluster, host }:
  let flake = builtins.getFlake cluster; in
  flake.inputs.belmont.lib.compose (builtins.fromTOML host) (builtins.fetchTree infra) flake.inputs";

/// The attribute of a composed system its toplevel is.
const TOPLEVEL: &str = "config.system.build.toplevel";

/// The attribute of a composed system its disk image is.
const IMAGE: &str = "config.system.build.image";

/// A cluster ready to evaluate: the [`Declaration`] it borrows, the infra directory it was read
/// from as a tree in the store, and the cluster's `flake.nix` and `flake.lock` as a tree of their
/// own, each pinned by its NAR hash.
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
/// use std::path::Path;
///
/// use build::{Cluster, Update};
/// use nix::{Daemon, FlakeRef};
///
/// # async fn evaluate(declaration: lock::Declaration, belmont: FlakeRef) -> build::Result<()> {
/// let mut daemon = Daemon::connect().await?;
/// let infra = Path::new("infra");
/// let cluster = Cluster::new(&mut daemon, &declaration, infra, &belmont, &Update::default()).await?;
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
    flake: Tree,
}

impl<'a> Cluster<'a> {
    /// Derives and locks the cluster's flake in the infra directory `infra`, which `declaration`
    /// was read from, with `belmont` as its belmont and the inputs `update` names locked again,
    /// and adds the infra directory `declaration` was read with and the flake to the store
    /// through `daemon`.
    ///
    /// # Errors
    ///
    /// [`Error::Module`](crate::Error::Module) when a fragment states an input whose name breaks
    /// its grammar, [`Error::Inputs`](crate::Error::Inputs) when the fragments state one name with
    /// two references, [`Error::Io`](crate::Error::Io) when a file of
    /// the flake fails to read or write, and [`Error::Nix`](crate::Error::Nix) when nix fails to
    /// read the fragments or lock the flake, or the daemon refuses a tree.
    pub async fn new(
        daemon: &mut Daemon,
        declaration: &'a Declaration,
        infra: &Path,
        belmont: &FlakeRef,
        update: &Update,
    ) -> Result<Self> {
        let flake = flake::lock(declaration, infra, belmont, update).await?;
        Ok(Cluster {
            declaration,
            infra: Tree::add(daemon, declaration.directory()).await?,
            flake: Tree::add(daemon, &flake).await?,
        })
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
    /// [`boots_own_image`](crate::boots_own_image) says so, and otherwise the base image of its
    /// platform, which [`Cluster::base_image`] evaluates.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn boot_image(&self, host: &Host) -> Result<Derivation<Image>> {
        if crate::boots_own_image(self.declaration, host) {
            self.image(host).await
        } else {
            self.base_image(host.platform()).await
        }
    }

    /// Returns the reference to the cluster's flake in the store, whose inputs are the ones every
    /// evaluation reads.
    #[must_use]
    pub fn flake(&self) -> FlakeRef {
        FlakeRef::from(&self.flake)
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

    use super::*;

    /// lock's fixture directory.
    pub(crate) fn fixture() -> PathBuf {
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

    /// Copies the directory `from` into `to`.
    pub(crate) fn copy(from: &Path, to: &Path) {
        for entry in fs::read_dir(from).expect("a directory") {
            let entry = entry.expect("an entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("a type").is_dir() {
                fs::create_dir_all(&target).expect("a directory");
                copy(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), &target).expect("a copy");
            }
        }
    }

    /// Opens lock's fixture under the known-answer root.
    pub(crate) fn fixture_declaration() -> Declaration {
        Declaration::open(fixture().join("clusters/dev"), &known_root()).expect("the fixture")
    }
}
