//! [`Cluster`]: the cluster a declaration in the store declares, ready to evaluate each host's
//! system and image with the belmont the declaration pins.

use std::path::PathBuf;

use identity::{Id, Name};
use lock::role::Role;
use lock::{CLUSTERS, Declaration, Host};
use nix::{Derivation, Expression, FlakeRef, Output, Platform, System, Tree};

use crate::error::Result;
use crate::evaluation::Evaluation;
use crate::image::Image;
use crate::input::Input;

/// The expression every evaluation runs: belmont's flake composes the host input over infra's
/// tree into a NixOS system.
const COMPOSE: &str = "{ belmont, infra, host }:
  (builtins.getFlake belmont).lib.compose (builtins.fromTOML host) (builtins.fetchTree infra)";

/// The attribute of a composed system its toplevel is.
const TOPLEVEL: &str = "config.system.build.toplevel";

/// The attribute of a composed system its disk image is.
const IMAGE: &str = "config.system.build.image";

/// A cluster as a declaration in the store declares it: its [`Declaration`], and infra's tree,
/// pinned by its NAR hash. belmont is the flake the declaration's belmont pin locks.
///
/// Every output evaluates one constant expression: belmont's `lib.compose` over a host's input and
/// infra's tree. Evaluation is pure and refuses import-from-derivation, so each output's store
/// path is a function of the host input, the tree and the pins, and a change outside a host's
/// selections leaves the host's store paths as they were.
///
/// # Examples
///
/// `belmont-nixos evaluate`: each system a builder builds, one line each.
///
/// ```no_run
/// use build::Cluster;
/// use identity::{Host, Id, Name};
/// use nix::{Daemon, StorePath, Tree};
///
/// # async fn evaluate(declaration: StorePath, cluster: Name, builder: Id<Host>) -> build::Result<()> {
/// let mut daemon = Daemon::connect().await?;
/// let infra = Tree::query(&mut daemon, &declaration).await?;
/// for evaluation in Cluster::new(infra, &cluster)?.evaluate(builder).await? {
///     println!("{evaluation}");
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cluster {
    declaration: Declaration,
    infra: Tree,
}

impl Cluster {
    /// Opens the declaration of the cluster `name` in `infra`, a declaration's directory in the
    /// store.
    ///
    /// # Errors
    ///
    /// [`Error::Lock`](crate::Error::Lock) when the declaration fails to open.
    pub fn new(infra: Tree, name: &Name) -> Result<Cluster> {
        let declaration = Declaration::open(
            PathBuf::from(infra.store_path())
                .join(CLUSTERS)
                .join(name.as_str()),
        )?;
        Ok(Cluster { declaration, infra })
    }

    /// Returns the cluster's declaration.
    #[must_use]
    pub fn declaration(&self) -> &Declaration {
        &self.declaration
    }

    /// Evaluates `host`'s system, whose toplevel's store path identifies it before it is built.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn system(&self, host: &Host) -> Result<Derivation<System>> {
        self.compose(&Input::host(&self.declaration, host), TOPLEVEL)
            .await
    }

    /// Evaluates `host`'s own image: its system's disk, which boots straight into it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn image(&self, host: &Host) -> Result<Derivation<Image>> {
        self.compose(&Input::host(&self.declaration, host), IMAGE)
            .await
    }

    /// Evaluates the generic image of `platform`: the disk of the system that composes no host,
    /// which a host boots with its credential before it converges.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn generic_image(&self, platform: Platform) -> Result<Derivation<Image>> {
        self.compose(&Input::generic(&self.declaration, platform), IMAGE)
            .await
    }

    /// Evaluates the image a new machine for `host` boots: its own image when no running host
    /// could build or serve its first closure, and otherwise the generic image of its platform.
    ///
    /// A host boots its own image when it holds the log, is an object host, or builds its own
    /// system, or when the cluster declares no builder.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn boot_image(&self, host: &Host) -> Result<Derivation<Image>> {
        if boots_own_image(&self.declaration, host) {
            self.image(host).await
        } else {
            self.generic_image(host.platform()).await
        }
    }

    /// Evaluates the system of each host `builder` builds for, in the order of the hosts' names.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when an evaluation fails.
    pub async fn evaluate(&self, builder: Id<identity::Host>) -> Result<Vec<Evaluation>> {
        let mut evaluations = Vec::new();
        for host in self.declaration.hosts() {
            if self.declaration.builder(host).map(Host::id) == Some(builder) {
                evaluations.push(Evaluation {
                    host: host.id(),
                    derivation: self.system(host).await?,
                });
            }
        }
        Ok(evaluations)
    }

    /// Evaluates `attribute` of the system `input` composes.
    async fn compose<T: Output>(&self, input: &Input, attribute: &str) -> Result<Derivation<T>> {
        let expression = Expression::new(COMPOSE)
            .argstr("belmont", FlakeRef::from(self.declaration.belmont()))
            .argstr("infra", FlakeRef::from(&self.infra))
            .arg_from_stdin("host", input.to_string());
        Ok(expression.evaluate(attribute).await?)
    }
}

/// Returns whether `host` boots its own image: whether no running host could build or serve its
/// first closure.
fn boots_own_image(declaration: &Declaration, host: &Host) -> bool {
    let roles = host.roles();
    roles.contains_key(&Role::Log)
        || roles.contains_key(&Role::Object)
        || declaration
            .builder(host)
            .is_none_or(|builder| builder.name() == host.name())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    /// lock's fixture directory.
    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../lock/tests/fixture")
    }

    /// Opens a copy of the fixture whose `cluster.toml` has `from` replaced by `to`, and returns
    /// whether its host `name` boots its own image.
    fn own_image(name: &str, from: &str, to: &str) -> bool {
        let dir = tempfile::tempdir().expect("a directory");
        let cluster = dir.path().join("clusters/dev");
        copy(&fixture(), dir.path());
        let manifest = cluster.join("cluster.toml");
        let text = fs::read_to_string(&manifest).expect("cluster.toml");
        assert!(text.contains(from), "cluster.toml states `{from}`");
        fs::write(&manifest, text.replacen(from, to, 1)).expect("the edit");
        let declaration = Declaration::open(&cluster).expect("the edited fixture");
        let host = declaration
            .host(&name.parse().expect("a name"))
            .expect("the host");
        boots_own_image(&declaration, host)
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

    const OBJECT: &str = r#"object      = ["local-server", "dev-3"]"#;
    const BUILDER: &str = r#"builder     = ["local-server", "dev-3"]"#;

    // The log's host, an object host and a builder of its own system boot their own images; a
    // host built by another builder boots the generic image.
    #[test]
    fn new_machine_boots_its_own_image_when_no_host_could_build_or_serve_it() {
        let declaration =
            Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
        let host = |name: &str| {
            declaration
                .host(&name.parse().expect("a name"))
                .expect("the host")
        };
        for (name, own) in [("local-server", true), ("dev-3", true), ("dev-5", false)] {
            assert_eq!(boots_own_image(&declaration, host(name)), own, "{name}");
        }
    }

    // Each condition alone gives the plain host its own image.
    #[test]
    fn each_condition_alone_boots_the_host_its_own_image() {
        assert!(!own_image("dev-5", OBJECT, OBJECT));
        assert!(own_image(
            "dev-5",
            r#"log         = "local-server""#,
            r#"log         = "dev-5""#
        ));
        assert!(own_image(
            "dev-5",
            OBJECT,
            r#"object      = ["local-server", "dev-3", "dev-5"]"#
        ));
        assert!(own_image(
            "dev-5",
            BUILDER,
            r#"builder     = ["local-server", "dev-5", "dev-3"]"#
        ));
    }
}
