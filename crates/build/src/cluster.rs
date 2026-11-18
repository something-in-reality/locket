//! [`Cluster`]: an opened declaration's infra directory in the store, ready to evaluate
//! each host's system and image with the belmont the declaration pins.

use std::fmt::Display;

use lock::{Declaration, Host};
use nix::{Daemon, Derivation, Expression, FlakeRef, Output, Platform, System, Tree};
use protocol::Role;

use crate::configuration::Configuration;
use crate::darwin;
use crate::error::Result;
use crate::image::Image;

/// The expression every evaluation runs: belmont's flake composes the host's configuration over
/// infra's tree into a system of the host's class.
const COMPOSE: &str = "{ belmont, infra, host }:
  (builtins.getFlake belmont).lib.compose (builtins.fromTOML host) (builtins.fetchTree infra)";

/// The attribute of a composed system its toplevel is.
const TOPLEVEL: &str = "config.system.build.toplevel";

/// The attribute of a composed system its disk image is.
const IMAGE: &str = "config.system.build.image";

/// A cluster ready to evaluate: the [`Declaration`] it borrows, and the infra directory it was read
/// from as a tree in the store, pinned by its NAR hash. belmont is the flake the declaration's belmont pin
/// locks.
///
/// Every output evaluates one constant expression: belmont's `lib.compose` over a host's
/// configuration and infra's tree. Evaluation is pure and refuses import-from-derivation, so each
/// output's store path is a function of the host's configuration, the tree and the pins, and a
/// change outside a host's imports leaves the host's store paths as they were.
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

    /// Evaluates `host`'s system, whose toplevel's store path identifies it before it is built.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn system(&self, host: &Host) -> Result<Derivation<System>> {
        self.compose(&Configuration::host(self.declaration, host), TOPLEVEL)
            .await
    }

    /// Evaluates the darwin host `host`'s system, whose toplevel's store path identifies it before
    /// it is built.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn darwin_system(
        &self,
        host: &lock::darwin::Host,
    ) -> Result<Derivation<darwin::System>> {
        self.compose(
            &darwin::Configuration::new(self.declaration, host),
            TOPLEVEL,
        )
        .await
    }

    /// Evaluates `host`'s own image: its system's disk, which boots straight into it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn image(&self, host: &Host) -> Result<Derivation<Image>> {
        self.compose(&Configuration::host(self.declaration, host), IMAGE)
            .await
    }

    /// Evaluates the base image of `platform`: the disk of the system that composes no host,
    /// which a host boots with its credential before it converges.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn base_image(&self, platform: Platform) -> Result<Derivation<Image>> {
        self.compose(&Configuration::base(self.declaration, platform), IMAGE)
            .await
    }

    /// Evaluates the image a new machine for `host` boots: its own image when no running host
    /// could build or serve its first closure, and otherwise the base image of its platform,
    /// which [`Cluster::base_image`] evaluates.
    ///
    /// A host boots its own image when it holds the log, is an object host, or builds its own
    /// system, or when the cluster declares no builder.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn boot_image(&self, host: &Host) -> Result<Derivation<Image>> {
        if self.boots_own_image(host) {
            self.image(host).await
        } else {
            self.base_image(host.platform()).await
        }
    }

    /// Returns whether a new machine for `host` boots its own image: whether no running host
    /// could build or serve its first closure.
    #[must_use]
    pub fn boots_own_image(&self, host: &Host) -> bool {
        boots_own_image(self.declaration, host)
    }

    /// Evaluates `attribute` of the system `configuration` composes.
    async fn compose<T: Output>(
        &self,
        configuration: &impl Display,
        attribute: &str,
    ) -> Result<Derivation<T>> {
        let expression = Expression::new(COMPOSE)
            .argstr("belmont", FlakeRef::from(self.declaration.belmont()))
            .argstr("infra", FlakeRef::from(&self.infra))
            .arg_from_stdin("host", configuration.to_string());
        Ok(expression.evaluate(attribute).await?)
    }
}

/// Returns whether `host` boots its own image: whether no running host could build or serve its
/// first closure.
fn boots_own_image(declaration: &Declaration, host: &Host) -> bool {
    let mut held = declaration.topology().roles().held(host.name());
    held.any(|role| matches!(role, Role::Log | Role::Object))
        || declaration
            .builder(host)
            .is_none_or(|builder| builder.name() == host.name())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    use identity::{Root, Seed};
    use lock::{Manifest, Pin};

    use super::*;

    /// lock's fixture directory.
    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../lock/tests/fixture")
    }

    /// Opens a copy of the fixture whose `cluster.toml` has `from` replaced by `to`, resolved
    /// afresh with each pin locked to its own reference, and returns whether its host `name`
    /// boots its own image.
    async fn own_image(name: &str, from: &str, to: &str) -> bool {
        let dir = tempfile::tempdir().expect("a directory");
        let cluster = dir.path().join("clusters/dev");
        copy(&fixture(), dir.path());
        fs::remove_file(cluster.join("cluster.lock")).expect("cluster.lock");
        let manifest = cluster.join("cluster.toml");
        let text = fs::read_to_string(&manifest).expect("cluster.toml");
        assert!(text.contains(from), "cluster.toml states `{from}`");
        fs::write(&manifest, text.replacen(from, to, 1)).expect("the edit");
        let declaration = Manifest::open(&cluster)
            .expect("the edited fixture")
            .lock(&known_root(), &BTreeSet::new(), async |_, reference| {
                Ok::<_, lock::Error>(Pin {
                    reference: reference.clone(),
                    locked: reference.clone(),
                })
            })
            .await
            .expect("the edited fixture");
        let host = declaration
            .host(&name.parse().expect("a name"))
            .expect("the host");
        boots_own_image(&declaration, host)
    }

    /// The root lock's fixture is authored under: the bytes 0 to 31.
    pub(crate) fn known_root() -> Seed<Root> {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("root.seed");
        let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
        fs::write(&path, hex).expect("the root seed file");
        Seed::load(&path).expect("the known-answer root")
    }

    /// Opens lock's fixture under the known-answer root, refusing to resolve a pin.
    pub(crate) async fn fixture_declaration() -> Declaration {
        Manifest::open(fixture().join("clusters/dev"))
            .expect("the fixture")
            .lock(&known_root(), &BTreeSet::new(), async |name, _| {
                Err::<Pin, _>(lock::Error::Declared(format!("expected a pin of {name}")))
            })
            .await
            .expect("the fixture")
    }

    /// Copies the directory `from` into `to`.
    fn copy(from: &Path, to: &Path) {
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

    const OBJECT: &str = r#"object  = ["local-server", "dev-3"]"#;
    const BUILDER: &str = r#"builder = ["local-server", "dev-3"]"#;

    // The log's host, an object host and a builder of its own system boot their own images; a
    // host built by another builder boots the base image.
    #[tokio::test]
    async fn new_machine_boots_its_own_image_when_no_host_could_build_or_serve_it() {
        for (name, own) in [("local-server", true), ("dev-3", true), ("dev-5", false)] {
            assert_eq!(own_image(name, OBJECT, OBJECT).await, own, "{name}");
        }
    }

    // Each condition alone gives the plain host its own image.
    #[tokio::test]
    async fn each_condition_alone_boots_the_host_its_own_image() {
        assert!(
            own_image(
                "dev-5",
                r#"log     = "local-server""#,
                r#"log     = "dev-5""#
            )
            .await
        );
        assert!(
            own_image(
                "dev-5",
                OBJECT,
                r#"object  = ["local-server", "dev-3", "dev-5"]"#
            )
            .await
        );
        assert!(
            own_image(
                "dev-5",
                BUILDER,
                r#"builder = ["local-server", "dev-5", "dev-3"]"#
            )
            .await
        );
    }
}
