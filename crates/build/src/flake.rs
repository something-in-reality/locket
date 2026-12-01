//! [`Flake`]: an opened declaration's infrastructure directory and its locked flake in the store,
//! with each host's state version, ready to evaluate each host's system and image with the inputs
//! the flake locks.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::Path;

use declaration::{CLUSTERS, Class, Declaration, Host, StateVersion};
use identity::Name;
use nix::{Daemon, Derivation, Expression, FlakeRef, Output, Platform, System, Tree};

use crate::configuration::Configuration;
use crate::error::{Error, Result};
use crate::image::Image;
use crate::inputs;

/// The expression every evaluation runs: the cluster's flake gives its locked inputs, and its
/// belmont composes the host's configuration over infrastructure's tree with them into a system of
/// the host's class, NixOS or darwin.
const COMPOSE: &str = "{ infrastructure, cluster, host }:
  let flake = builtins.getFlake cluster; in
  flake.inputs.belmont.lib.compose (builtins.fromTOML host) (builtins.fetchTree infrastructure) flake.inputs";

/// The expression whose attribute `nixos` or `darwin` is the newest state version that class's
/// module system states in the cluster's flake: nixpkgs' release, and nix-darwin's
/// `system.maxStateVersion`.
const STATE_VERSION: &str = r#"{ cluster }:
  let
    inherit (builtins.getFlake cluster) inputs;
    lib = import "${inputs.nixpkgs}/lib";
  in
  {
    nixos = lib.trivial.release;
    darwin = (import "${inputs.nix-darwin}/eval-config.nix" { inherit lib; modules = [ ]; }).config.system.maxStateVersion;
  }"#;

/// The attribute of a composed system its toplevel is.
const TOPLEVEL: &str = "config.system.build.toplevel";

/// The attribute of a composed system its disk image is.
const IMAGE: &str = "config.system.build.image";

/// A cluster's flake ready to evaluate: the [`Declaration`] it borrows, the infrastructure
/// directory it was read from as a tree in the store, the cluster's `flake.nix` and `flake.lock` as
/// a tree of their own, each pinned by its NAR hash, and each host's state version as
/// `cluster.lock` records it.
///
/// Every output evaluates one constant expression: the cluster's belmont's `lib.compose` over a
/// host's configuration, infrastructure's tree and the cluster's locked inputs. Evaluation is pure
/// and refuses import-from-derivation, so each output's store path is a function of the host's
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
/// use build::Flake;
/// use nix::{Daemon, FlakeRef};
///
/// # async fn evaluate(declaration: declaration::Declaration, belmont: FlakeRef) -> build::Result<()> {
/// let mut daemon = Daemon::connect().await?;
/// let infrastructure = Path::new("infrastructure");
/// let flake = Flake::new(&mut daemon, &declaration, infrastructure, &belmont).await?;
/// for host in declaration.hosts() {
///     let derivation = flake.system(host).await?;
///     println!("{} {}", host.name(), derivation.drv_path());
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flake<'a> {
    declaration: &'a Declaration,
    infrastructure: Tree,
    flake: Tree,
    state_versions: BTreeMap<Name, StateVersion>,
}

impl<'a> Flake<'a> {
    /// Derives and locks the cluster's flake in the infrastructure directory `infrastructure`,
    /// which `declaration` was read from, with `belmont` as its belmont and locked again to it,
    /// adds the infrastructure directory `declaration` was read with and the flake to the store
    /// through `daemon`, and records in `cluster.lock` the state version of each host new to it:
    /// the newest its class's module system states in the flake.
    ///
    /// # Errors
    ///
    /// [`Error::Module`] when a module states an input whose name breaks its grammar,
    /// [`Error::Inputs`] when the modules state one name with two references, [`Error::Io`] when
    /// a file of the flake fails to read or write, [`Error::Nix`] when nix fails to read the
    /// modules, lock the flake or evaluate a state version, or the daemon refuses a tree, and
    /// [`Error::Record`] when `cluster.lock` fails to write.
    pub async fn new(
        daemon: &mut Daemon,
        declaration: &'a Declaration,
        infrastructure: &Path,
        belmont: &FlakeRef,
    ) -> Result<Self> {
        let flake = Tree::add(
            daemon,
            &inputs::locked(declaration, infrastructure, belmont).await?,
        )
        .await?;
        let state_versions =
            state_versions(declaration, infrastructure, &FlakeRef::from(&flake)).await?;
        Ok(Flake {
            declaration,
            infrastructure: Tree::add(daemon, declaration.directory()).await?,
            flake,
            state_versions,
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
        self.compose(&self.configuration(host), TOPLEVEL).await
    }

    /// Evaluates `host`'s own image: its system's disk, which boots straight into it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub(crate) async fn image(&self, host: &Host) -> Result<Derivation<Image>> {
        self.compose(&self.configuration(host), IMAGE).await
    }

    /// Evaluates the base image of `platform` for a host of state version `state_version`: the
    /// disk of the system that composes no host, which the host boots with its credential before
    /// it converges, and so the system its state is first installed with.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub(crate) async fn base_image(
        &self,
        platform: Platform,
        state_version: &StateVersion,
    ) -> Result<Derivation<Image>> {
        let configuration = Configuration::base(platform, state_version.clone());
        self.compose(&configuration, IMAGE).await
    }

    /// Evaluates the image a new machine for `host` boots: its own image when
    /// [`boots_own_image`](crate::boots_own_image) says so, and otherwise the base image of its
    /// platform and state version, which [`Flake::base_image`] evaluates.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn boot_image(&self, host: &Host) -> Result<Derivation<Image>> {
        if crate::boots_own_image(self.declaration, host) {
            self.image(host).await
        } else {
            self.base_image(host.platform(), self.state_version(host))
                .await
        }
    }

    /// Returns the name of the image [`Flake::boot_image`] evaluates for `host`, equal for every
    /// host that boots the same image: the host's name for its own image, and
    /// `base-<platform>-<state version>` for a base image, as `base-aarch64-linux-26.11`.
    #[must_use]
    pub fn boot_image_name(&self, host: &Host) -> String {
        if crate::boots_own_image(self.declaration, host) {
            return host.name().to_string();
        }
        let state_version = match self.state_version(host) {
            StateVersion::Release(release) => release.clone(),
            StateVersion::Number(number) => number.to_string(),
        };
        format!("base-{}-{state_version}", host.platform())
    }

    /// Returns `host`'s state version, as `cluster.lock` records it.
    ///
    /// # Panics
    ///
    /// Panics when `host` is no host of the declaration, every one of which
    /// [`Flake::new`] records.
    fn state_version(&self, host: &Host) -> &StateVersion {
        &self.state_versions[host.name()]
    }

    /// Returns `host`'s configuration, with its state version.
    fn configuration(&self, host: &Host) -> Configuration {
        Configuration::host(self.declaration, host, self.state_version(host).clone())
    }

    /// Returns the reference to the cluster's flake in the store, whose inputs are the ones every
    /// evaluation reads.
    #[must_use]
    pub fn reference(&self) -> FlakeRef {
        FlakeRef::from(&self.flake)
    }

    /// Evaluates `attribute` of the system `configuration` composes.
    async fn compose<T: Output>(
        &self,
        configuration: &impl Display,
        attribute: &str,
    ) -> Result<Derivation<T>> {
        let expression = Expression::new(COMPOSE)
            .argstr("infrastructure", FlakeRef::from(&self.infrastructure))
            .argstr("cluster", self.reference())
            .arg_from_stdin("host", configuration.to_string());
        Ok(expression.evaluate(attribute).await?)
    }
}

/// Returns each host of `declaration`, read from the infrastructure directory `infrastructure`, by
/// its name with its state version: the one `cluster.lock` records, or for a host new to it, the
/// newest its class's module system states in the cluster's flake `flake`, which `cluster.lock`
/// records from then on.
async fn state_versions(
    declaration: &Declaration,
    infrastructure: &Path,
    flake: &FlakeRef,
) -> Result<BTreeMap<Name, StateVersion>> {
    let classes: BTreeSet<Class> = declaration
        .hosts()
        .filter(|host| declaration.state_version(host).is_none())
        .map(Host::class)
        .collect();
    let mut newest = BTreeMap::new();
    for class in classes {
        let version: StateVersion = Expression::new(STATE_VERSION)
            .argstr("cluster", flake)
            .value(class.as_str())
            .await?;
        newest.insert(class, version);
    }
    let dir = infrastructure
        .join(CLUSTERS)
        .join(declaration.name().as_str());
    declaration
        .record(dir, |class| newest[&class].clone())
        .map_err(Error::Record)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use identity::{Root, Seed};

    use super::*;

    /// declaration's fixture directory.
    pub(crate) fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../declaration/tests/fixture")
    }

    /// The root declaration's fixture is authored under: the bytes 0 to 31.
    pub(crate) fn known_root() -> Seed<Root> {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("root.seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs::write(&path, hex).expect("the root seed file");
        Seed::read(&path).expect("the known-answer root")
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

    /// Opens declaration's fixture under the known-answer root.
    pub(crate) fn fixture_declaration() -> Declaration {
        Declaration::open(fixture().join("clusters/dev"), &known_root()).expect("the fixture")
    }
}
