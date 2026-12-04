//! [`Flake`]: a locket's locked flake in the store with each host's configuration, ready to
//! evaluate each host's system, its `configuration.json` and its image.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

use declaration::{Class, Host, Locket, StateVersion};
use identity::{Name, Root, Seed};
use nix::{
    Daemon, Derivation, Expression, FileSystemObject, FlakeRef, Output, Platform, System, Tree,
};
use provider::{Required, Requirements, Value, async_trait};

use crate::configuration::{self, Configuration, LocketConfiguration};
use crate::error::{Error, Result};
use crate::image::Image;
use crate::inputs::{self, Directory};
use crate::system;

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
/// it reads each host's configuration from.
const HOSTS: &str = "hosts";

/// The output that holds the base system of each platform and state version, and its directory.
const BASES: &str = "bases";

/// The file of the tree that holds the reference to the declaration tree.
const INFRASTRUCTURE: &str = "infrastructure";

/// The output that holds what `lib.locket` evaluates, and the file of its configuration.
const LOCKET: &str = "locket";

/// The attribute of a composed system its toplevel is.
const TOPLEVEL: &str = "config.system.build.toplevel";

/// The attribute of a composed system its disk image is.
const IMAGE: &str = "config.system.build.image";

/// The attribute of a composed system its `configuration.json` is.
const CONFIGURATION: &str = "config.system.build.configuration";

/// The function a system's `configuration.json` is read by, as the file its toplevel links; the
/// store paths it names are values to compare, not references.
const READ: &str =
    "file: builtins.fromJSON (builtins.unsafeDiscardStringContext (builtins.readFile file))";

/// The function the locket's own requirements are read by, of `lib.locket`'s evaluation.
const REQUIREMENTS: &str = "locket: locket.config.locket.requirements";

/// A locket's flake ready to evaluate: the [`Locket`] it borrows, its `flake.nix` and
/// `flake.lock` as a tree in the store, and that tree with the reference to the declaration tree,
/// the locket's configuration and each host's, and each host's state version.
///
/// Every output is the input `locket`'s `lib.compose` over a host's configuration, the
/// declaration tree, the locket's locked inputs and every module of locket's `modules/`.
/// Evaluation is pure and refuses import-from-derivation, so each output's store path is a
/// function of the host's configuration, the tree and `flake.lock`; the flake is pinned by its
/// NAR hash, so nix answers a system it has evaluated from its evaluation cache.
///
/// # Examples
///
/// ```no_run
/// use build::{Evaluate as _, Flake};
/// use nix::Daemon;
///
/// # async fn evaluate(locket: declaration::Locket) -> build::Result<()> {
/// let mut daemon = Daemon::connect(Daemon::SOCKET).await?;
/// let flake = Flake::new(&mut daemon, &locket, &build::source()).await?;
/// for host in locket.hosts() {
///     let system = flake.configuration(host).await?;
///     println!("{}: {} units", host.name(), system.units.len());
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Flake<'a> {
    locket: &'a Locket,
    flake: Tree,
    systems: Tree,
    state_versions: BTreeMap<Name, StateVersion>,
}

impl<'a> Flake<'a> {
    /// Derives and locks the flake of `locket` for the locket source `source`, adds the locket's
    /// directory and the flake to the store through `daemon`, and writes each host's
    /// configuration with its state version.
    ///
    /// # Errors
    ///
    /// [`Error::Part`] when a part states an input whose name breaks its grammar,
    /// [`Error::Inputs`] when the parts state one name with two references, [`Error::Io`] when a
    /// file of the flake fails to read or write, [`Error::Nix`] when nix fails to read the parts,
    /// lock the flake or evaluate a state version, or the daemon refuses a tree, and
    /// [`Error::StateVersion`] when the locket states no `state-version` of a class it has hosts
    /// of.
    pub async fn new(daemon: &mut Daemon, locket: &'a Locket, source: &FlakeRef) -> Result<Self> {
        let locked = inputs::locked(locket, source).await?;
        let flake = Tree::add(daemon, &FileSystemObject::Directory(locked.clone())).await?;
        let state_versions = state_versions(locket, &FlakeRef::from(&flake)).await?;
        let infrastructure = Tree::add(daemon, locket.directory()).await?;
        let systems = systems(locked, &infrastructure, locket, &state_versions);
        Ok(Flake {
            locket,
            flake,
            systems: Tree::add(daemon, &systems).await?,
            state_versions,
        })
    }

    /// Returns the locket.
    #[must_use]
    pub fn locket(&self) -> &'a Locket {
        self.locket
    }

    /// Returns the reference to the locket's flake in the store, whose inputs every evaluation
    /// reads.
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

/// Evaluates what a locket declares: each host's system, its `configuration.json` and its
/// images, and what the locket requires beside its hosts. [`Flake`] implements it, and a test's
/// evaluation in its place.
#[async_trait]
pub trait Evaluate: Send + Sync {
    /// Evaluates `host`'s system, of the host's class, whose toplevel's store path identifies it
    /// before it is built.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the evaluation fails.
    async fn system(&self, host: &Host) -> Result<Derivation<System>>;

    /// Evaluates `host`'s `configuration.json`, as its toplevel links it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the evaluation fails, which includes a refusal of the host's
    /// configuration: a unit or prefix out of its grammar, two units of one service, and an
    /// ingress no host implements.
    async fn configuration(&self, host: &Host) -> Result<system::System>;

    /// Evaluates `host`'s own image: its system's disk, which boots straight into it, as the
    /// first store host of a locket whose log holds no `Declaration` boots.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the evaluation fails.
    async fn image(&self, host: &Host) -> Result<Derivation<Image>>;

    /// Evaluates the base image on `host`'s platform and of its state version: the system that
    /// composes no host and runs the daemon and the builder, which a new host boots with its
    /// credential and converges from.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the evaluation fails.
    async fn base_image(&self, host: &Host) -> Result<Derivation<Image>>;

    /// Evaluates what the locket requires beside its hosts: the `locket` module of
    /// `[locket] modules`' parts.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when the evaluation fails.
    async fn requirements(&self) -> Result<Requirements>;
}

#[async_trait]
impl Evaluate for Flake<'_> {
    async fn system(&self, host: &Host) -> Result<Derivation<System>> {
        self.compose(HOSTS, host.name().as_str(), TOPLEVEL).await
    }

    async fn configuration(&self, host: &Host) -> Result<system::System> {
        let path = format!("{HOSTS}.\"{}\".{CONFIGURATION}", host.name());
        Ok(FlakeRef::from(&self.systems).apply(&path, READ).await?)
    }

    async fn image(&self, host: &Host) -> Result<Derivation<Image>> {
        self.compose(HOSTS, host.name().as_str(), IMAGE).await
    }

    async fn base_image(&self, host: &Host) -> Result<Derivation<Image>> {
        let base = base(host.system(), &self.state_versions[host.name()]);
        self.compose(BASES, &base, IMAGE).await
    }

    async fn requirements(&self) -> Result<Requirements> {
        Ok(FlakeRef::from(&self.systems)
            .apply(LOCKET, REQUIREMENTS)
            .await?)
    }
}

/// Returns what `locket` requires of the world: `requirements`, its own, and each host's of its
/// evaluated `systems`, with its machine and the public key of each signing key its records
/// name, derived under `root`.
///
/// # Errors
///
/// [`Error::Declaration`] when `root` is not the locket's key, and [`Error::Missing`] when
/// `systems` lacks a host of the locket.
pub fn required(
    locket: &Locket,
    root: &Seed<Root>,
    requirements: Requirements,
    systems: &BTreeMap<Name, system::System>,
) -> Result<Required> {
    let mut hosts = BTreeMap::new();
    for host in locket.hosts() {
        let system = systems.get(host.name()).ok_or_else(|| Error::Missing {
            host: host.name().clone(),
        })?;
        let credential = locket.credential(root, host)?;
        let public_keys = (system.requirements.records.iter())
            .filter_map(|record| match &record.value {
                Value::PublicKey { public_key } => Some(public_key),
                Value::Text(_) => None,
            })
            .map(|name| {
                let key = credential.seed().ed25519_key(name).verifying_key();
                (name.clone(), key.to_bytes())
            })
            .collect();
        let required = provider::Host {
            name: host.name().clone(),
            id: host.id(),
            system: host.system(),
            machine: host.machine().cloned(),
            requirements: system.requirements.clone(),
            public_keys,
        };
        hosts.insert(host.name().clone(), required);
    }
    Ok(Required {
        locket: provider::Locket {
            name: locket.name().clone(),
            id: locket.id(),
        },
        requirements,
        hosts,
    })
}

/// Returns the locket's flake `locked` with what its outputs read, as a tree to add to the
/// store: the reference to the declaration tree `infrastructure`, the locket's configuration,
/// each host's configuration as `hosts/<name>`, and the base system's of each platform and state
/// version of a host as `bases/<platform>-<state version>`.
fn systems(
    locked: Directory,
    infrastructure: &Tree,
    locket: &Locket,
    state_versions: &BTreeMap<Name, StateVersion>,
) -> FileSystemObject {
    let file = |text: String| FileSystemObject::Regular {
        executable: false,
        contents: text.into_bytes(),
    };
    let mut hosts = BTreeMap::new();
    let mut bases = BTreeMap::new();
    for host in locket.hosts() {
        let state_version = &state_versions[host.name()];
        let configuration = Configuration::host(locket, host, state_version.clone());
        hosts.insert(
            host.name().as_str().into(),
            file(configuration::render(&configuration)),
        );
        let configuration = Configuration::base(host.system(), state_version.clone());
        let name = base(host.system(), state_version);
        bases.insert(name.into(), file(configuration::render(&configuration)));
    }
    let mut entries = locked;
    entries.insert(
        OsString::from(INFRASTRUCTURE),
        file(FlakeRef::from(infrastructure).to_string()),
    );
    entries.insert(
        OsString::from(LOCKET),
        file(configuration::render(&LocketConfiguration::new(locket))),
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

/// Returns each host of `locket` by its name with the state version `[locket] state-version`
/// states for its class. A class it states none of is refused with the newest its module system
/// states in the locket's flake `flake`, which a locket new to the class takes.
async fn state_versions(locket: &Locket, flake: &FlakeRef) -> Result<BTreeMap<Name, StateVersion>> {
    let stated: BTreeMap<Name, StateVersion> = locket
        .hosts()
        .filter_map(|host| Some((host.name().clone(), host.state_version()?.clone())))
        .collect();
    let missing: BTreeSet<Class> = locket
        .hosts()
        .filter(|host| !stated.contains_key(host.name()))
        .map(Host::class)
        .collect();
    if missing.is_empty() {
        return Ok(stated);
    }
    let mut classes = Vec::new();
    for class in missing {
        let expression = Expression::new(STATE_VERSION).argstr("locket", flake);
        classes.push((class, expression.value(class.as_str()).await?));
    }
    Err(Error::StateVersion {
        file: locket.file().to_owned(),
        classes,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use expect_test::expect;
    use identity::{Root, Seed};
    use provider::DomainName;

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

    /// Opens declaration's fixture under the known-answer root.
    pub(crate) fn fixture_declaration() -> Locket {
        Locket::open(fixture().join("chain/dev.toml"), &known_root()).expect("the fixture")
    }

    /// Copies the directory `from` into `to`.
    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).expect("a directory");
        for entry in fs::read_dir(from).expect("a directory") {
            let entry = entry.expect("an entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("a type").is_dir() {
                copy(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), &target).expect("a copy");
            }
        }
    }

    /// Writes into `dir` this checkout's locket source with `modules/` this crate's
    /// `tests/modules`, its fixture module `edge` that implements ingress, and returns its
    /// reference.
    fn source(dir: &Path) -> FlakeRef {
        let top = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let files = [
            "flake.nix",
            "flake.lock",
            "rust-toolchain.toml",
            "Cargo.toml",
            "Cargo.lock",
        ];
        for file in files {
            fs::copy(top.join(file), dir.join(file)).expect("a copy");
        }
        for directory in ["nix", "core", "bin"] {
            copy(&top.join(directory), &dir.join(directory));
        }
        copy(&top.join("core/build/tests/modules"), &dir.join("modules"));
        FlakeRef::from(format!("path:{}", dir.display()))
    }

    /// Opens a copy of declaration's fixture in `dir`, where its flake keeps its lock.
    fn copied(dir: &Path) -> Locket {
        let top = dir.join("fixture");
        copy(&fixture(), &top);
        Locket::open(top.join("chain/dev.toml"), &known_root()).expect("the fixture")
    }

    /// The fixture's flake, with the source [`source`] writes in `dir`.
    async fn flake<'a>(daemon: &mut Daemon, locket: &'a Locket, dir: &Path) -> Flake<'a> {
        let source = dir.join("source");
        fs::create_dir_all(&source).expect("a directory");
        let flake = Flake::new(daemon, locket, &self::source(&source)).await;
        flake.expect("the fixture's flake")
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    // The fixture evaluates through its generated flake: `dev-5`'s `configuration.json` holds its
    // unit `web` with its grant and what it requires; `dev-3`, the edge, requires every name the
    // ingress offers and admits HTTPS; `local-server`'s builder is the core's unit `builder`; the
    // Mac holds no unit; and the locket requires its own record, and the hosts' requirements with
    // each machine and the public key of `dev-5`'s signing key `dkim`.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "evaluates nix's fixture through the nix daemon, fetching the inputs it locks"]
    async fn fixture_evaluates_through_its_flake() {
        let mut daemon = Daemon::connect(Daemon::SOCKET).await.expect("the daemon");
        let dir = tempfile::tempdir().expect("a directory");
        let locket = copied(dir.path());
        let flake = flake(&mut daemon, &locket, dir.path()).await;
        let configuration = async |host: &str| {
            let host = locket.host(&name(host)).expect("the host");
            flake.configuration(host).await.expect("the configuration")
        };

        let web = configuration("dev-5").await;
        let unit = &web.units[&name("web")];
        assert_eq!(unit.service, "web");
        let prefixes = |prefixes: &[log::Prefix]| -> Vec<String> {
            prefixes.iter().map(ToString::to_string).collect()
        };
        assert_eq!(prefixes(&unit.grant.append), ["web"]);
        assert_eq!(prefixes(&unit.grant.read), ["notes/shared"]);
        assert_eq!(unit.grant.serves[0].to_string(), "locket/http/1");
        let www: DomainName = "www.example.com".parse().expect("a name");
        assert!(web.requirements.names.contains(&www));
        assert_eq!(web.requirements.ports.tcp, [22..=22, 8443..=8443]);
        assert_eq!(web.requirements.buckets[&name("media")].services, ["web"]);

        let edge = configuration("dev-3").await;
        assert!(edge.units.is_empty());
        assert!(edge.requirements.names.contains(&www));
        assert!(edge.requirements.ports.tcp.contains(&(443..=443)));

        let builder = configuration("local-server").await;
        assert_eq!(builder.units[&name("builder")].service, "locket-builder");
        let mac = configuration("laptop").await;
        assert_eq!(mac.units[&name("builder")].service, "locket-builder");

        let mut systems = BTreeMap::new();
        for host in locket.hosts() {
            systems.insert(
                host.name().clone(),
                configuration(host.name().as_str()).await,
            );
        }
        let requirements = flake
            .requirements()
            .await
            .expect("the locket's requirements");
        let required =
            required(&locket, &known_root(), requirements, &systems).expect("the requirements");
        let dmarc = Value::Text(String::from("v=DMARC1; p=reject"));
        assert_eq!(required.requirements.records[0].value, dmarc);
        assert_eq!(required.hosts.len(), 4);
        let dev_5 = known_root().child(&name("dev")).child(&name("dev-5"));
        let dkim = dev_5.ed25519_key("dkim").verifying_key().to_bytes();
        assert_eq!(required.hosts[&name("dev-5")].public_keys["dkim"], dkim);
        assert!(required.hosts[&name("local-server")].machine.is_some());
        assert_eq!(
            required.hosts[&name("dev-5")].requirements,
            web.requirements
        );
    }

    /// Evaluates `dev-5`'s `configuration.json` of the fixture's `flake` with `module` beside its
    /// modules and, given `alone`, as the locket's only host, and returns its failed assertions.
    async fn refused(flake: &Flake<'_>, module: &str, alone: bool) -> String {
        let systems = if alone {
            "specialArgs.systems = { dev-5 = extended; };"
        } else {
            ""
        };
        let text = format!(
            r#"{{ systems }}: let
              host = (builtins.getFlake systems).hosts."dev-5";
              extended = host.extendModules {{ modules = [ ({{ lib, ... }}: {module}) ]; {systems} }};
            in {{ configuration = builtins.readFile extended.{CONFIGURATION}; }}"#
        );
        let evaluated = Expression::new(&text)
            .argstr("systems", FlakeRef::from(&flake.systems))
            .value::<String>("configuration")
            .await;
        let Err(nix::Error::Exit { message, .. }) = evaluated else {
            panic!("a refusal, not {evaluated:?}");
        };
        let (_, failed) = message
            .split_once("Failed assertions:")
            .expect("failed assertions");
        let lines = failed
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty());
        lines.collect::<Vec<_>>().join("\n")
    }

    // A malformed prefix, two units of one service, and an ingress no host implements are each
    // refused in evaluation, in locket's words.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "evaluates nix's fixture through the nix daemon, fetching the inputs it locks"]
    async fn evaluation_refuses_what_the_types_cannot() {
        let mut daemon = Daemon::connect(Daemon::SOCKET).await.expect("the daemon");
        let dir = tempfile::tempdir().expect("a directory");
        let locket = copied(dir.path());
        let flake = flake(&mut daemon, &locket, dir.path()).await;
        let prefix = r#"{ locket.units.web.append = lib.mkForce [ "Web/" ]; }"#;
        let duplicate = r#"{ locket.units.copy.service = "web"; }"#;
        let refusals = [
            refused(&flake, prefix, false).await,
            refused(&flake, duplicate, false).await,
            refused(&flake, "{ }", true).await,
        ];
        expect![[r#"
            - invalid prefix `Web/` of unit `web`: expected names joined by `/`, each lowercase letters, digits and `-`
            - duplicate unit of service `web`: `copy` and `web`
            - unimplemented ingress of host `dev-5`
            help: enable on one host a module that sets `locket.ingress.controller`"#]]
        .assert_eq(&refusals.join("\n"));
    }
}
