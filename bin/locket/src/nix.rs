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

const FEATURES: [&str; 2] = ["--extra-experimental-features", "nix-command flakes"];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to run `{command}`")]
    Run {
        command: String,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Exited(#[from] Exited),
    #[error("failed to read the output of `{command}`")]
    Json {
        command: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid source of the app `{app}`")]
    Definition {
        app: Name,
        #[source]
        source: manifest::Error,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Nix<'a> {
    pub(crate) machine: &'a Machine,
}

impl Nix<'_> {
    /// Returns the attribute `locket` of the flake in `directory`, or `None` if a release of
    /// another format evaluated it.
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

    pub(crate) async fn locket(self, directory: &Path) -> Result<Locket, Error> {
        let flake = format!("{}#.locket.locket", directory.display());
        self.json(nix(["eval", "--json", flake.as_str()])).await
    }

    /// Returns the app `name`: its package `default`, its world and its `component.toml`.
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

    /// Serves this machine's store, for reading alone, to the nix that writes `asked`.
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

    pub(crate) async fn init(self, directory: &Path, template: &str) -> Result<(), Error> {
        let mut command = nix(["flake", "init", "--template", template]);
        command.directory = Some(directory.display().to_string());
        self.run(command).await.map(drop)
    }

    async fn json<T: DeserializeOwned>(self, command: Command) -> Result<T, Error> {
        let shown = shown(&command);
        let printed = self.run(command).await?;
        serde_json::from_slice(&printed).map_err(|source| Error::Json {
            command: shown,
            source,
        })
    }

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

/// Returns the program that runs the command of the release that the files in `directory` lock.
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

fn shown(command: &Command) -> String {
    let words = std::iter::once(&command.program).chain(&command.arguments);
    words.map(String::as_str).collect::<Vec<_>>().join(" ")
}

fn nix<'a>(arguments: impl IntoIterator<Item = &'a str>) -> Command {
    Command::new("nix", FEATURES.into_iter().chain(arguments))
}
