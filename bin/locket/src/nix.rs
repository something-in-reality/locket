//! [`Nix`]: nix, run by the command on its machine through the machine's programs.
//!
//! The command uses nix to read what only the locket's files and this machine's store contain:
//! - the attribute `locket` of the locket's flake, evaluated once ([`Nix::evaluate`]), or only
//!   the files of its lockets ([`Nix::lockets`]);
//! - each app's flake input, which that evaluation fetched, read from the store ([`Nix::app`]);
//! - the derivations a builder is missing, as `nix-store --export` writes their closure
//!   ([`Nix::requisites`], [`Nix::export`]).
//!
//! It also builds a Mac's system when installing locket on the Mac ([`Nix::build`]), realises
//! the base image that the flake specifies for a platform when a machine of that platform is
//! created ([`Nix::image`]), and relocks the flake's inputs ([`Nix::update`]).

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{StreamExt as _, TryStreamExt as _};
use kernel::{Command, Proc, Process};
use manifest::{Flake, Locket, Printed};
use schema::Name;
use schema::declaration::{Built, Platform, World};
use schema::nix::{Derivation, Exited, StorePath};
use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_util::io::ReaderStream;

use crate::release;

/// The maximum number of lines of a program's standard error included in its failure.
const LINES: usize = 10;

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
    /// An app's source is not a package with exactly one world.
    #[error("no world found in the source of the app `{app}`")]
    World {
        /// The app.
        app: Name,
        /// The underlying error.
        #[source]
        source: anyhow::Error,
    },
}

/// nix, run through the programs of the machine that the command runs on.
#[derive(Clone, Copy)]
pub(crate) struct Nix<'a> {
    /// The machine's programs.
    pub(crate) proc: &'a dyn Proc,
    /// The machine's root, under which the store paths that nix prints are read.
    pub(crate) root: &'a Path,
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
    /// Returns [`Error::Unbuilt`] if `printed` has no such package, and [`Error::World`] if the
    /// source does not declare exactly one world.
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
        let relative = Path::new(&input.source.0);
        let directory = &self
            .root
            .join(relative.strip_prefix("/").unwrap_or(relative));
        let world = release::world(directory).map_err(|source| Error::World {
            app: name.clone(),
            source,
        })?;
        let component = match std::fs::read_to_string(directory.join(manifest::Component::FILE)) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(source) => {
                return Err(Error::Run {
                    command: format!("read {}", directory.display()),
                    source,
                });
            }
        };
        Ok(Flake {
            built: Built {
                path: package.path.clone(),
                derivation: Derivation {
                    path: package.derivation.clone(),
                    platform,
                },
            },
            world: World {
                imports: world.imports,
                exports: world.exports,
            },
            component,
        })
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
        let printed = self.run(command, &[]).await?;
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

    /// Returns `paths` from this machine's store, each after the paths it refers to, as
    /// `nix-store --export` writes them. The stream ends with an error if the program exits
    /// unsuccessfully.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Run`] if the program does not start.
    pub(crate) fn export(
        self,
        paths: &[StorePath],
    ) -> Result<BoxStream<'static, schema::Result<Bytes>>, Error> {
        let arguments = std::iter::once("--export".to_owned());
        let command = program(
            "nix-store",
            arguments.chain(paths.iter().map(ToString::to_string)),
        );
        let shown = shown(&command);
        let Process {
            stdout,
            mut stderr,
            status,
            ..
        } = self.proc.spawn(command).map_err(|source| Error::Run {
            command: shown.clone(),
            source,
        })?;
        let ended = futures::stream::once(async move {
            let mut written = Vec::new();
            let _read = stderr.read_to_end(&mut written).await;
            match status.await {
                Ok(0) => None,
                Ok(code) => Some(Err(schema::Error::Reject(format!(
                    "`{shown}` exited with status {code}: {}",
                    last(&written)
                )))),
                Err(error) => Some(Err(schema::Error::Retry(error.to_string()))),
            }
        })
        .filter_map(std::future::ready);
        let content =
            ReaderStream::new(stdout).map_err(|error| schema::Error::Retry(error.to_string()));
        Ok(Box::pin(content.chain(ended)))
    }

    /// Realises the output `out` of `derivation` in this machine's store, and returns it.
    ///
    /// # Errors
    ///
    /// Returns nix's error, or [`Error::Printed`] if it does not print a store path.
    pub(crate) async fn build(self, derivation: &Derivation) -> Result<StorePath, Error> {
        let output = format!("{}^out", derivation.path);
        let command = nix(["build", "--no-link", "--print-out-paths", output.as_str()]);
        self.path(command).await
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

    /// Relocks the inputs `inputs` of the flake in `directory`, or every input if `inputs` is
    /// empty.
    ///
    /// # Errors
    ///
    /// Returns nix's error.
    pub(crate) async fn update(self, directory: &Path, inputs: &[String]) -> Result<(), Error> {
        let flake = directory.display().to_string();
        let arguments = ["flake", "update"].into_iter().map(str::to_owned);
        let arguments = arguments.chain(inputs.iter().cloned());
        let arguments = arguments.chain(["--flake".to_owned(), flake]);
        let command = program(
            "nix",
            FEATURES.into_iter().map(str::to_owned).chain(arguments),
        );
        self.run(command, &[]).await.map(drop)
    }

    /// Returns the output of `command`, parsed as JSON.
    async fn json<T: DeserializeOwned>(self, command: Command) -> Result<T, Error> {
        let shown = shown(&command);
        let printed = self.run(command, &[]).await?;
        serde_json::from_slice(&printed).map_err(|source| Error::Json {
            command: shown,
            source,
        })
    }

    /// Returns the store path `command` prints on its first line.
    async fn path(self, command: Command) -> Result<StorePath, Error> {
        let shown = shown(&command);
        let printed = self.run(command, &[]).await?;
        let printed = String::from_utf8_lossy(&printed);
        let first = printed.lines().next().unwrap_or_default().trim();
        first.parse().map_err(|_| Error::Printed {
            command: shown,
            what: "store path",
            printed: first.to_owned(),
        })
    }

    /// Runs `command` to completion with `input` written to its standard input, and returns its
    /// standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Run`] if it does not start, and [`Error::Exited`] if it exits
    /// unsuccessfully, with the last lines it wrote to standard error.
    pub(crate) async fn run(self, command: Command, input: &[u8]) -> Result<Vec<u8>, Error> {
        run(self.proc, command, input).await
    }
}

/// Runs `command` through `proc` to completion with `input` written to its standard input, and
/// returns its standard output.
///
/// # Errors
///
/// Same as [`Nix::run`].
pub(crate) async fn run(proc: &dyn Proc, command: Command, input: &[u8]) -> Result<Vec<u8>, Error> {
    let shown = shown(&command);
    let failed = |source: io::Error| Error::Run {
        command: shown.clone(),
        source,
    };
    let Process {
        mut stdin,
        mut stdout,
        mut stderr,
        status,
    } = proc.spawn(command).map_err(failed)?;
    let fed = async move {
        stdin.write_all(input).await?;
        stdin.shutdown().await
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (fed, read, _) = tokio::join!(
        fed,
        stdout.read_to_end(&mut out),
        stderr.read_to_end(&mut err)
    );
    let status = status.await.map_err(failed)?;
    if status != 0 {
        return Err(Error::Exited(Exited {
            program: shown,
            status,
            output: last(&err),
        }));
    }
    fed.map_err(failed)?;
    read.map_err(failed)?;
    Ok(out)
}

/// Returns the last [`LINES`] non-blank lines of `written`.
fn last(written: &[u8]) -> String {
    let written = String::from_utf8_lossy(written);
    let lines: Vec<&str> = written
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(LINES)..].join("\n")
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
pub(crate) fn program(program: &str, arguments: impl IntoIterator<Item = String>) -> Command {
    Command {
        program: program.to_owned(),
        arguments: arguments.into_iter().collect(),
        environment: Vec::new(),
        directory: None,
    }
}
