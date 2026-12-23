//! [`Nix`]: nix, run by the command through its machine's programs, to read what only the locket's
//! files and this machine's store hold: the attribute `locket` of the locket's flake, evaluated once
//! ([`Nix::evaluate`]), or its files alone ([`Nix::locket`]); each app's input, which that evaluation
//! fetched ([`Nix::app`]); and the derivations that the builder copies ([`Nix::serve`]). It also
//! instantiates locket's flake templates ([`Nix::init`]), and runs the locket that the files lock
//! ([`locked`]).

use std::ffi::OsString;
use std::io;
use std::path::Path;

use bytes::Bytes;
use futures::stream::BoxStream;
use manifest::{Definition, Flake, Input, Locket, Printed};
use schema::Name;
use schema::declaration::Built;
use schema::nix::{Derivation, Exited};
use schema::programs::Command;
use serde::de::DeserializeOwned;
use tokio::io::AsyncReadExt as _;
use unsafe_::Process;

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
    /// nix printed JSON that is not of the type the command reads.
    #[error("failed to read the output of `{command}`")]
    Json {
        /// The command.
        command: String,
        /// Where and why the JSON does not read.
        #[source]
        source: serde_json::Error,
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
    /// Returns the attribute `locket` of the flake in `directory`, evaluated once by nix: the
    /// locket's files, each host's configuration and each app's input; or `None` if another release
    /// of locket than that of `format` evaluated them, which reads and declares them.
    ///
    /// # Errors
    ///
    /// Returns nix's error, or [`Error::Json`] if its output does not read.
    pub(crate) async fn evaluate(
        self,
        directory: &Path,
        format: u32,
    ) -> Result<Option<Printed>, Error> {
        let flake = format!("{}#.locket", directory.display());
        let command = nix(["eval", "--json", flake.as_str()]);
        let shown = shown(&command);
        let printed: serde_json::Value = self.json(command).await?;
        if printed["format"] != format {
            return Ok(None);
        }
        let printed = serde_json::from_value(printed);
        printed.map(Some).map_err(|source| Error::Json {
            command: shown,
            source,
        })
    }

    /// Returns the locket of the flake in `directory`, its files as nix evaluates them, without
    /// evaluating any host.
    ///
    /// # Errors
    ///
    /// Same as [`Nix::evaluate`].
    pub(crate) async fn locket(self, directory: &Path) -> Result<Locket, Error> {
        let flake = format!("{}#.locket.locket", directory.display());
        self.json(nix(["eval", "--json", flake.as_str()])).await
    }

    /// Returns the app `name`, whose flake input is `input`: the output and derivation of its
    /// package `default`, and the world and `component.toml` of the input's source in the store.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Definition`] if the source does not read ([`Definition::read`]).
    pub(crate) fn app(self, name: &Name, input: &Input) -> Result<Flake, Error> {
        let directory = &self.machine.path(Path::new(input.source.as_str()));
        let definition = Definition::read(directory).map_err(|source| Error::Definition {
            app: name.clone(),
            source,
        })?;
        Ok(Flake {
            built: Built {
                path: input.package.path.clone(),
                derivation: Derivation {
                    path: input.package.derivation.clone(),
                    platform: input.platform,
                },
            },
            definition,
        })
    }

    /// Serves this machine's store to the nix that writes `asked`, as `nix-store --serve` does,
    /// which reads the store and refuses every write. The stream ends with an error if the program
    /// exits unsuccessfully.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Run`] if the program does not start.
    pub(crate) fn serve(
        self,
        asked: BoxStream<'static, schema::Result<Bytes>>,
    ) -> Result<BoxStream<'static, schema::Result<Bytes>>, Error> {
        let command = Command::new("nix-store", ["--serve"]);
        let shown = shown(&command);
        let process = (self.machine.proc.spawn(command)).map_err(|source| Error::Run {
            command: shown,
            source,
        })?;
        Ok(process.output(asked))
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
        let printed = self.run(command).await?;
        serde_json::from_slice(&printed).map_err(|source| Error::Json {
            command: shown,
            source,
        })
    }

    /// Runs `command` to completion, and returns its standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Run`] if it does not start, and [`Error::Exited`] if it exits
    /// unsuccessfully, with the last lines it wrote to standard error.
    async fn run(self, command: Command) -> Result<Vec<u8>, Error> {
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
        Ok(out)
    }
}

/// Returns the program that runs, with `arguments`, the command of the release of locket that the
/// files in `directory` lock.
pub fn locked(
    directory: &Path,
    arguments: impl IntoIterator<Item = OsString>,
) -> std::process::Command {
    let mut command = std::process::Command::new("nix");
    command.args(FEATURES).arg("run");
    command.arg(format!("{}#locket", directory.display()));
    command.arg("--").args(arguments);
    command
}

/// Returns `command` formatted for display.
fn shown(command: &Command) -> String {
    let words = std::iter::once(&command.program).chain(&command.arguments);
    words.map(String::as_str).collect::<Vec<_>>().join(" ")
}

/// Returns the command that runs `nix` with its features and `arguments`.
fn nix<'a>(arguments: impl IntoIterator<Item = &'a str>) -> Command {
    Command::new("nix", FEATURES.into_iter().chain(arguments))
}
