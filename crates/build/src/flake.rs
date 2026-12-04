//! [`Flake`]: an opened declaration's declaration and its locked flake in the store,
//! with each host's configuration, ready to evaluate each host's system and image with the inputs
//! the flake locks.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;

use declaration::dns::Records;
use declaration::{Class, Host, Locket, StateVersion};
use identity::Name;
use nix::{
    Daemon, Derivation, Expression, FileSystemObject, FlakeRef, Output, Platform, System, Tree,
};
use protocol::process::{SecretName, Secrets};
use serde::Deserialize;

use crate::configuration::{self, Configuration, LocketConfiguration};
use crate::error::{Error, Result};
use crate::image::Image;
use crate::inputs::{self, Directory};

/// The expression whose attribute `nixos` or `darwin` is the newest state version that class's
/// module system states in the locket's flake: nixpkgs' release, and nix-darwin's
/// `system.maxStateVersion`.
const STATE_VERSION: &str = r#"{ locket }:
  let
    inherit (builtins.getFlake locket) inputs;
    lib = import "${inputs.nixpkgs}/lib";
  in
  {
    nixos = lib.trivial.release;
    darwin = (import "${inputs.nix-darwin}/eval-config.nix" { inherit lib; modules = [ ]; }).config.system.maxStateVersion;
  }"#;

/// The output of the locket's flake that holds each host's system, and the directory of the tree
/// it reads the host's configuration from.
const HOSTS: &str = "hosts";

/// The output of the locket's flake that holds the base system of each host's platform, and the
/// directory of the tree it reads the configuration from.
const BASES: &str = "bases";

/// The file of the locket's tree that holds the reference to the declaration tree.
const INFRASTRUCTURE: &str = "infrastructure";

/// The output of the locket's flake that holds what `lib.locket` evaluates of the locket's own
/// modules, and the file of the tree it reads the locket's configuration from.
const LOCKET_OUTPUT: &str = "locket";

/// The function the locket's records are evaluated by, of `lib.locket`'s evaluation.
const RECORDS: &str = "locket: locket.config.dns";

/// The attribute of a composed system its toplevel is.
const TOPLEVEL: &str = "config.system.build.toplevel";

/// The attribute of a composed system its disk image is.
const IMAGE: &str = "config.system.build.image";

/// The attribute of a composed system that holds its configuration, `options.locket`.
const LOCKET: &str = "config.locket";

/// The function [`Requirements`] are evaluated by, of a composed system's `options.locket`.
const REQUIREMENTS: &str = "locket: locket.requirements";

/// What a host's composed system requires of the locket, as `lib.compose` writes its
/// `locket.requirements`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    /// The secrets the host reads.
    pub secrets: SecretRequirements,
    /// What a NixOS host requires of the accounts; none of a darwin host.
    #[serde(default)]
    pub accounts: declaration::Requirements,
}

/// The secrets a host reads, as its composed system holds them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretRequirements {
    /// The secrets the host's process opens: its services' and each reader's.
    pub opened: Secrets,
    /// The names `locket.secrets` gives the host's users, of which each reader is given those
    /// it has a file of.
    pub named: BTreeSet<SecretName>,
}

/// A locket's flake ready to evaluate: the [`Locket`] it borrows, the infrastructure
/// directory it was read from as a tree in the store, the locket's `flake.nix` and `flake.lock` as
/// a tree of their own, and that tree with each host's configuration and the reference to the
/// declaration tree, each pinned by its NAR hash, and each host's state version as
/// `[locket] state-version` states it for the host's class.
///
/// Every output is the locket's input `locket`'s `lib.compose` over a host's configuration,
/// infrastructure's tree and the locket's locked inputs, which the flake's outputs state.
/// Evaluation is pure and refuses import-from-derivation, so each output's
/// store path is a function of the host's configuration, the tree and `flake.lock`, and a change
/// outside a host's imports leaves the host's store paths as they were. The flake is pinned by its
/// NAR hash, so nix answers a system it has evaluated from its evaluation cache.
///
/// # Examples
///
/// `locket deploy`: each host's system, evaluated to its derivation.
///
/// ```no_run
/// use std::path::Path;
///
/// use build::{Evaluate as _, Flake};
/// use nix::Daemon;
///
/// # async fn evaluate(declaration: declaration::Locket) -> build::Result<()> {
/// let mut daemon = Daemon::connect(Daemon::SOCKET).await?;
/// let infrastructure = Path::new("infrastructure");
/// let flake = Flake::new(&mut daemon, &declaration, infrastructure).await?;
/// for host in declaration.hosts() {
///     let derivation = flake.system(host).await?;
///     println!("{} {}", host.name(), derivation.drv_path());
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flake<'a> {
    declaration: &'a Locket,
    flake: Tree,
    systems: Tree,
    state_versions: BTreeMap<Name, StateVersion>,
}

impl<'a> Flake<'a> {
    /// Derives and locks the locket's flake in the declaration `infrastructure`,
    /// which `declaration` was read from, adds the declaration `declaration` was read
    /// with and the flake to the store through `daemon`, and writes each host's state version into
    /// its configuration.
    ///
    /// # Errors
    ///
    /// [`Error::Module`] when a module states an input whose name breaks its grammar,
    /// [`Error::Inputs`] when the modules state one name with two references, [`Error::Io`] when
    /// a file of the flake fails to read or write, [`Error::Nix`] when nix fails to read the
    /// modules, lock the flake or evaluate a state version, or the daemon refuses a tree, and
    /// [`Error::StateVersion`] when the locket states no `state-version` of a class it has hosts
    /// of.
    pub async fn new(
        daemon: &mut Daemon,
        declaration: &'a Locket,
        infrastructure: &Path,
    ) -> Result<Self> {
        let locked = inputs::locked(declaration, infrastructure).await?;
        let flake = Tree::add(daemon, &FileSystemObject::Directory(locked.clone())).await?;
        let state_versions = state_versions(declaration, &FlakeRef::from(&flake)).await?;
        let infrastructure = Tree::add(daemon, declaration.directory()).await?;
        let systems = systems(locked, &infrastructure, declaration, &state_versions);
        Ok(Flake {
            declaration,
            flake,
            systems: Tree::add(daemon, &systems).await?,
            state_versions,
        })
    }

    /// Returns the locket's declaration.
    #[must_use]
    pub fn declaration(&self) -> &'a Locket {
        self.declaration
    }

    /// Evaluates `host`'s own image: its system's disk, which boots straight into it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub(crate) async fn image(&self, host: &Host) -> Result<Derivation<Image>> {
        self.compose(HOSTS, host.name().as_str(), IMAGE).await
    }

    /// Evaluates the base image of the system that composes no host, on `host`'s platform and of
    /// its state version: the disk `host` boots with its credential before it converges, and so
    /// the system its state is first installed with.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub(crate) async fn base_image(&self, host: &Host) -> Result<Derivation<Image>> {
        let base = base(host.platform(), &self.state_versions[host.name()]);
        self.compose(BASES, &base, IMAGE).await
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
            self.base_image(host).await
        }
    }

    /// Returns the reference to the locket's flake in the store, whose inputs are the ones every
    /// evaluation reads.
    #[must_use]
    pub fn reference(&self) -> FlakeRef {
        FlakeRef::from(&self.flake)
    }

    /// Evaluates `attribute` of the system the flake's output `output` holds as `name`.
    async fn compose<T: Output>(
        &self,
        output: &str,
        name: &str,
        attribute: &str,
    ) -> Result<Derivation<T>> {
        let path = format!("{output}.\"{name}\".{attribute}");
        Ok(FlakeRef::from(&self.systems).evaluate(&path).await?)
    }
}

/// Evaluates a host's system: the locket's flake does, and a test's evaluation in its place.
pub trait Evaluate {
    /// Evaluates `host`'s system, of the host's class, whose toplevel's store path identifies it
    /// before it is built.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    fn system(&self, host: &Host) -> impl Future<Output = Result<Derivation<System>>>;

    /// Evaluates what `host` requires of the locket ([`Requirements`]).
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    fn requirements(&self, host: &Host) -> impl Future<Output = Result<Requirements>>;

    /// Evaluates the records the `locket.dns` of the locket's `[locket] modules` states.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    fn records(&self) -> impl Future<Output = Result<Records>>;
}

impl Evaluate for Flake<'_> {
    async fn system(&self, host: &Host) -> Result<Derivation<System>> {
        self.compose(HOSTS, host.name().as_str(), TOPLEVEL).await
    }

    async fn requirements(&self, host: &Host) -> Result<Requirements> {
        let path = format!("{HOSTS}.\"{}\".{LOCKET}", host.name());
        Ok(FlakeRef::from(&self.systems)
            .apply(&path, REQUIREMENTS)
            .await?)
    }

    async fn records(&self) -> Result<Records> {
        Ok(FlakeRef::from(&self.systems)
            .apply(LOCKET_OUTPUT, RECORDS)
            .await?)
    }
}

/// Returns the locket's flake `locked` with what its outputs read, as a tree to add to the store:
/// the reference to the declaration tree `infrastructure` as `infrastructure`, the locket's
/// configuration as `locket`, and for each
/// host of `declaration`, the host's configuration, with its state version from
/// `state_versions`, as `hosts/<name>`, and the configuration of the base system on each platform
/// and state version of a host as `bases/<platform>-<state version>`, which [`base`] names.
fn systems(
    locked: Directory,
    infrastructure: &Tree,
    declaration: &Locket,
    state_versions: &BTreeMap<Name, StateVersion>,
) -> FileSystemObject {
    let file = |text: String| FileSystemObject::Regular {
        executable: false,
        contents: text.into_bytes(),
    };
    let mut hosts = BTreeMap::new();
    let mut bases = BTreeMap::new();
    for host in declaration.hosts() {
        let state_version = &state_versions[host.name()];
        let configuration = Configuration::host(declaration, host, state_version.clone());
        hosts.insert(
            host.name().as_str().into(),
            file(configuration::render(&configuration)),
        );
        let configuration = Configuration::base(host.platform(), state_version.clone());
        let name = base(host.platform(), state_version);
        bases.insert(name.into(), file(configuration::render(&configuration)));
    }
    let mut entries = locked;
    entries.insert(
        OsString::from(INFRASTRUCTURE),
        file(FlakeRef::from(infrastructure).to_string()),
    );
    entries.insert(
        OsString::from(LOCKET_OUTPUT),
        file(configuration::render(&LocketConfiguration::new(
            declaration,
        ))),
    );
    entries.insert(OsString::from(HOSTS), FileSystemObject::Directory(hosts));
    entries.insert(OsString::from(BASES), FileSystemObject::Directory(bases));
    FileSystemObject::Directory(entries)
}

/// Returns the name of the base system on `platform` of `state_version` in the flake's `bases`.
fn base(platform: Platform, state_version: &StateVersion) -> String {
    match state_version {
        StateVersion::Release(release) => format!("{platform}-{release}"),
        StateVersion::Number(number) => format!("{platform}-{number}"),
    }
}

/// Returns each host of `declaration` by its name with its state version, the one its
/// `[locket] state-version` states for its class. A class the locket states none of is refused
/// with the newest its module system states in the locket's flake `flake`, the release a
/// locket new to the class takes; the locket's owner states it, as the release of hosts already
/// installed is the one they were first installed with.
async fn state_versions(
    declaration: &Locket,
    flake: &FlakeRef,
) -> Result<BTreeMap<Name, StateVersion>> {
    let stated: BTreeMap<Name, StateVersion> = declaration
        .hosts()
        .filter_map(|host| Some((host.name().clone(), host.state_version()?.clone())))
        .collect();
    let missing: Vec<&Host> = declaration
        .hosts()
        .filter(|host| !stated.contains_key(host.name()))
        .collect();
    if missing.is_empty() {
        return Ok(stated);
    }
    let classes: BTreeSet<Class> = missing.iter().map(|host| host.class()).collect();
    let mut newest = Vec::new();
    for class in classes {
        let version: StateVersion = Expression::new(STATE_VERSION)
            .argstr("locket", flake)
            .value(class.as_str())
            .await?;
        newest.push((class, version));
    }
    Err(Error::StateVersion {
        file: declaration.file().to_owned(),
        classes: newest,
    })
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
    pub(crate) fn fixture_declaration() -> Locket {
        Locket::open(fixture().join("chain/dev.toml"), &known_root()).expect("the fixture")
    }
}
