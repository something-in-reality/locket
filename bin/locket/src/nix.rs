//! [`Nix`]: nix, run by the command on its machine through the machine's programs.
//!
//! The command uses nix to read what only the locket's files and this machine's store contain:
//! - the attribute `locket` of the locket's flake, evaluated once ([`Nix::evaluate`]), or only
//!   the files of its lockets ([`Nix::lockets`]);
//! - each app's flake input, which that evaluation fetched, read from the store ([`Nix::app`]);
//! - the derivations a builder is missing, their closure ([`Nix::requisites`]), each one's
//!   registration in the store as a narinfo ([`Nix::registrations`]) and its NAR
//!   ([`Nix::dump`]);
//! - what a system boots, from its derivation, which exists before the system is built
//!   ([`Nix::boots`]).
//!
//! It also realises the base image that the flake specifies for a platform when a machine of that
//! platform is created ([`Nix::image`]), and instantiates locket's flake templates
//! ([`Nix::init`]).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use bytes::Bytes;
use futures::stream::BoxStream;
use kernel::{Command, Process};
use manifest::{Definition, Flake, Locket, Printed};
use schema::declaration::{Built, Platform};
use schema::nix::narinfo::NarInfo;
use schema::nix::{Derivation, Exited, StorePath};
use schema::{Name, ParseError};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use simulation::Boot;
use tokio::io::AsyncReadExt as _;

use crate::Machine;

/// The arguments for nix's feature flags, which precede each command's own arguments.
const FEATURES: [&str; 2] = ["--extra-experimental-features", "nix-command flakes"];

/// An error returned when running nix fails.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A program did not start, or reading or writing its streams failed.
    #[error("failed to run `{command}`")]
    Run {
        /// The command.
        command: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// A program exited unsuccessfully.
    #[error(transparent)]
    Exited(#[from] Exited),
    /// A program printed output that does not parse.
    #[error("expected {what} from `{command}`, found `{printed}`")]
    Printed {
        /// The command.
        command: String,
        /// The kind of output expected.
        what: &'static str,
        /// The output it printed.
        printed: String,
    },
    /// `nix-store --dump-db` printed a registration that does not parse.
    #[error("failed to read the registrations printed by `nix-store --dump-db`")]
    Registration(#[from] ParseError),
    /// nix printed JSON that is not of the type the command reads.
    #[error("failed to read the output of `{command}`")]
    Json {
        /// The command.
        command: String,
        /// Where and why the JSON does not read.
        #[source]
        source: serde_json::Error,
    },
    /// The output of nix has no package of an app for the platform it is built on.
    #[error("no package of the app `{app}` for {platform} in the output of nix")]
    Unbuilt {
        /// The app.
        app: Name,
        /// The platform the app is built on.
        platform: Platform,
    },
    /// An app's source does not define a component.
    #[error("invalid source of the app `{app}`")]
    Definition {
        /// The app.
        app: Name,
        /// The underlying error.
        #[source]
        source: manifest::Error,
    },
}

/// nix, run through the programs of the machine that the command runs on. The store paths it
/// prints are read under the machine's root.
#[derive(Clone, Copy)]
pub(crate) struct Nix<'a> {
    /// The machine.
    pub(crate) machine: &'a Machine,
}

impl Nix<'_> {
    /// Returns the attribute `locket` of the flake in `directory`, evaluated once by nix: each
    /// locket's file and each host's configuration.
    ///
    /// # Errors
    ///
    /// Returns nix's error, or [`Error::Json`] if its output does not read.
    pub(crate) async fn evaluate(self, directory: &Path) -> Result<Printed, Error> {
        let flake = format!("{}#locket", directory.display());
        self.json(nix(["eval", "--json", flake.as_str()])).await
    }

    /// Returns each locket of the flake in `directory`, its file as nix evaluates it, without
    /// evaluating any host.
    ///
    /// # Errors
    ///
    /// Same as [`Nix::evaluate`].
    pub(crate) async fn lockets(self, directory: &Path) -> Result<BTreeMap<Name, Locket>, Error> {
        let flake = format!("{}#locket.lockets", directory.display());
        self.json(nix(["eval", "--json", flake.as_str()])).await
    }

    /// Returns the app `name` of the locket `locket` from `printed`: the output and derivation of
    /// its package `default` on `platform`, and the world and `component.toml` of its flake
    /// input's source in the store.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unbuilt`] if `printed` has no such package, and [`Error::Definition`] if
    /// the source does not read ([`Definition::read`]).
    pub(crate) fn app(
        self,
        printed: &Printed,
        locket: &Name,
        name: &Name,
        platform: Platform,
    ) -> Result<Flake, Error> {
        let unbuilt = || Error::Unbuilt {
            app: name.clone(),
            platform,
        };
        let input = (printed.apps.get(locket)).and_then(|apps| apps.get(name));
        let input = input.ok_or_else(unbuilt)?;
        let package = input.packages.get(&platform).ok_or_else(unbuilt)?;
        let directory = &self.machine.path(Path::new(input.source.as_str()));
        let definition = Definition::read(directory).map_err(|source| Error::Definition {
            app: name.clone(),
            source,
        })?;
        Ok(Flake {
            built: Built {
                path: package.path.clone(),
                derivation: Derivation {
                    path: package.derivation.clone(),
                    platform,
                },
            },
            definition,
        })
    }

    /// Returns what each of `derivations` that builds a NixOS system boots, as the derivation links it
    /// into the system. One that this machine's store does not have, or that builds none, is left
    /// out.
    ///
    /// # Errors
    ///
    /// Returns nix's error, or [`Error::Json`] if nix prints derivations in another format.
    pub(crate) async fn boots(
        self,
        derivations: &BTreeSet<StorePath>,
    ) -> Result<BTreeMap<StorePath, Boot>, Error> {
        let stored = |path: &&StorePath| self.machine.path(Path::new(path.as_str())).exists();
        let stored: BTreeSet<&StorePath> = derivations.iter().filter(stored).collect();
        if stored.is_empty() {
            return Ok(BTreeMap::new());
        }
        let shown = ["derivation", "show"].into_iter();
        let shown = nix(shown.chain(stored.iter().map(|path| path.as_str())));
        let shown: Derivations = self.json(shown).await?;
        let boots = stored.into_iter().filter_map(|path| {
            let name = Path::new(path.as_str()).file_name()?.to_str()?;
            let derivations = &shown.derivations;
            let derivation = derivations.get(name).or(derivations.get(path.as_str()))?;
            Some((path.clone(), derivation.structured_attrs.as_ref()?.boot()?))
        });
        Ok(boots.collect())
    }

    /// Returns the closure of `paths` in this machine's store, as
    /// `nix-store --query --requisites` prints it.
    ///
    /// # Errors
    ///
    /// Returns nix's error, or [`Error::Printed`] for a line that is not a store path.
    pub(crate) async fn requisites(self, paths: &[StorePath]) -> Result<Vec<StorePath>, Error> {
        let arguments = ["--query", "--requisites"].into_iter().map(str::to_owned);
        let arguments = arguments.chain(paths.iter().map(ToString::to_string));
        let command = program("nix-store", arguments);
        let shown = shown(&command);
        let (printed, _) = self.run(command).await?;
        let printed = String::from_utf8_lossy(&printed);
        let parsed = printed.lines().map(|line| {
            line.parse().map_err(|_| Error::Printed {
                command: shown.clone(),
                what: "store path",
                printed: line.to_owned(),
            })
        });
        parsed.collect()
    }

    /// Returns the narinfo of each of `paths` in this machine's store, as the store registers it
    /// ([`NarInfo::registrations`]).
    ///
    /// # Errors
    ///
    /// Returns nix's error, or [`Error::Registration`] if its output does not parse.
    pub(crate) async fn registrations(self, paths: &[StorePath]) -> Result<Vec<NarInfo>, Error> {
        let dump = async |arguments| {
            let (printed, _) = self.run(program("nix-store", arguments)).await?;
            Ok(printed)
        };
        NarInfo::registrations(paths, dump).await
    }

    /// Returns the NAR of `path` in this machine's store, as `nix-store --dump` writes it. The
    /// stream ends with an error if the program exits unsuccessfully.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Run`] if the program does not start.
    pub(crate) fn dump(
        self,
        path: &StorePath,
    ) -> Result<BoxStream<'static, schema::Result<Bytes>>, Error> {
        let arguments = ["--dump".to_owned(), path.to_string()];
        let command = program("nix-store", arguments);
        let shown = shown(&command);
        let process = (self.machine.proc.spawn(command)).map_err(|source| Error::Run {
            command: shown,
            source,
        })?;
        Ok(process.output(Box::pin(futures::stream::empty())))
    }

    /// Realises the base image for `platform` specified by the flake in `directory`, its
    /// package `image`, in this machine's store, and returns its directory.
    ///
    /// # Errors
    ///
    /// Returns nix's error, or [`Error::Printed`] if it does not print a store path.
    pub(crate) async fn image(
        self,
        directory: &Path,
        platform: Platform,
    ) -> Result<StorePath, Error> {
        let installable = format!("{}#packages.{platform}.image", directory.display());
        let command = nix([
            "build",
            "--no-link",
            "--print-out-paths",
            installable.as_str(),
        ]);
        self.path(command).await
    }

    /// Instantiates the flake template `template`, a flake reference and its output, in
    /// `directory`, as `nix flake init` does.
    ///
    /// # Errors
    ///
    /// Returns nix's error, which it returns for a file of the template that differs from one
    /// already in `directory`.
    pub(crate) async fn init(self, directory: &Path, template: &str) -> Result<(), Error> {
        let mut command = nix(["flake", "init", "--template", template]);
        command.directory = Some(directory.display().to_string());
        self.run(command).await.map(drop)
    }

    /// Returns the output of `command`, parsed as JSON.
    async fn json<T: DeserializeOwned>(self, command: Command) -> Result<T, Error> {
        let shown = shown(&command);
        let (printed, _) = self.run(command).await?;
        serde_json::from_slice(&printed).map_err(|source| Error::Json {
            command: shown,
            source,
        })
    }

    /// Returns the store path `command` prints on its first line.
    async fn path(self, command: Command) -> Result<StorePath, Error> {
        let shown = shown(&command);
        let (printed, _) = self.run(command).await?;
        let printed = String::from_utf8_lossy(&printed);
        let first = printed.lines().next().unwrap_or_default().trim();
        first.parse().map_err(|_| Error::Printed {
            command: shown,
            what: "store path",
            printed: first.to_owned(),
        })
    }

    /// Runs `command` to completion, and returns its standard output and standard error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Run`] if it does not start, and [`Error::Exited`] if it exits
    /// unsuccessfully, with the last lines it wrote to standard error.
    async fn run(self, command: Command) -> Result<(Vec<u8>, String), Error> {
        let shown = shown(&command);
        let failed = |source: io::Error| Error::Run {
            command: shown.clone(),
            source,
        };
        let Process {
            mut stdout,
            mut stderr,
            status,
            ..
        } = self.machine.proc.spawn(command).map_err(failed)?;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let (read, _) = tokio::join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err));
        let status = status.await.map_err(failed)?;
        if !status.success() {
            return Err(Error::Exited(Exited {
                program: shown,
                status,
                output: schema::nix::tail(String::from_utf8_lossy(&err).lines()),
            }));
        }
        read.map_err(failed)?;
        Ok((out, String::from_utf8_lossy(&err).into_owned()))
    }
}

/// Derivations, by name, as `nix derivation show` prints them.
#[derive(Debug, Default, Deserialize)]
struct Derivations {
    #[serde(default)]
    derivations: BTreeMap<String, Shown>,
}

/// A derivation as `nix derivation show` prints it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shown {
    structured_attrs: Option<Attributes>,
}

/// The attributes with which NixOS builds a system.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attributes {
    #[serde(default)]
    build_command: String,
    #[serde(default)]
    kernel_params: Vec<String>,
}

impl Attributes {
    /// Returns what the system boots: the targets of the links `kernel` and `initrd` that its build
    /// writes, and its kernel's parameters. Returns `None` if the build writes no such links, as a
    /// Mac's does not.
    fn boot(&self) -> Option<Boot> {
        let linked = |link: &str| {
            let mut commands = self.build_command.lines();
            commands.find_map(
                |line| match line.split_whitespace().collect::<Vec<_>>().as_slice() {
                    ["ln", "-s", target, to] if *to == link => Some((*target).to_owned()),
                    _ => None,
                },
            )
        };
        Some(Boot {
            kernel: linked("$out/kernel")?,
            initrd: linked("$out/initrd")?,
            kernel_params: self.kernel_params.clone(),
        })
    }
}

/// Returns `command` formatted for display.
fn shown(command: &Command) -> String {
    let words = std::iter::once(&command.program).chain(&command.arguments);
    words.map(String::as_str).collect::<Vec<_>>().join(" ")
}

/// Returns the command that runs `nix` with its features and `arguments`.
fn nix<'a>(arguments: impl IntoIterator<Item = &'a str>) -> Command {
    let arguments = FEATURES.into_iter().chain(arguments).map(str::to_owned);
    program("nix", arguments)
}

/// Returns the command that runs `program` with `arguments`.
fn program(program: &str, arguments: impl IntoIterator<Item = String>) -> Command {
    Command {
        program: program.to_owned(),
        arguments: arguments.into_iter().collect(),
        environment: Vec::new(),
        directory: None,
    }
}

#[cfg(test)]
mod tests {
    use simulation::Boot;

    use super::Attributes;

    /// Returns what a system built by `build` boots.
    fn boot(build: &str) -> Option<Boot> {
        let attributes = Attributes {
            build_command: build.to_owned(),
            kernel_params: vec!["loglevel=4".to_owned()],
        };
        attributes.boot()
    }

    #[test]
    fn a_system_boots_what_its_build_links_as_its_kernel_and_initrd() {
        let build = "mkdir $out
  ln -s /nix/store/a-linux/Image $out/kernel
\
            ln -s /nix/store/a-linux-modules $out/kernel-modules
\
            ln -s /nix/store/b-initrd/initrd $out/initrd
";
        let expected = Boot {
            kernel: "/nix/store/a-linux/Image".to_owned(),
            initrd: "/nix/store/b-initrd/initrd".to_owned(),
            kernel_params: vec!["loglevel=4".to_owned()],
        };
        assert_eq!(boot(build), Some(expected));
        assert_eq!(
            boot(
                "mkdir $out
ln -s /nix/store/c $out/sw
"
            ),
            None
        );
    }
}
