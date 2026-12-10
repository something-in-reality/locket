//! [`Nix`]: nix, as the command runs it on its machine, through the machine's programs.
//!
//! The command reads of nix what only the locket's files and this machine's store hold: the
//! attribute `locket` of the locket's flake, evaluated once ([`Nix::evaluate`]), or its lockets'
//! files alone ([`Nix::lockets`]); each app's flake, locked, evaluated on the platform it is built
//! on, and read from the store ([`Nix::app`]); and the derivations a builder lacks, as
//! `nix-store --export` writes their closure ([`Nix::requisites`], [`Nix::export`]). It builds a
//! Mac's system where it brings the Mac in ([`Nix::build`]), and locks the flake's inputs again
//! ([`Nix::update`]).

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{StreamExt as _, TryStreamExt as _};
use kernel::{Command, Proc, Process};
use manifest::{Flake, Printed, Read, Source};
use schema::declaration::{Built, Platform, World};
use schema::nix::{Derivation, StorePath};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_util::io::ReaderStream;

use crate::release;

/// The most lines of a program's standard error its failure carries.
const LINES: usize = 10;

/// The arguments of nix's feature flags, before each command's own.
const FEATURES: [&str; 2] = ["--extra-experimental-features", "nix-command flakes"];

/// Why nix did not answer.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A program did not start, or its streams did not read or write.
    #[error("failed to run `{command}`")]
    Run {
        /// The command.
        command: String,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// A program exited unsuccessfully.
    #[error("`{command}` exited with status {status}: {stderr}")]
    Exited {
        /// The command.
        command: String,
        /// Its exit status.
        status: i32,
        /// The last lines it wrote to standard error.
        stderr: String,
    },
    /// A program printed what does not parse.
    #[error("`{command}` printed no {what}: `{printed}`")]
    Printed {
        /// The command.
        command: String,
        /// What it should have printed.
        what: &'static str,
        /// What it printed.
        printed: String,
    },
    /// An app's source is no package of one world.
    #[error("the source of `{reference}` states no world")]
    World {
        /// The app's flake reference.
        reference: String,
        /// Why.
        #[source]
        source: anyhow::Error,
    },
}

/// nix, run through the programs of the machine the command runs on.
#[derive(Clone, Copy)]
pub(crate) struct Nix<'a> {
    /// The machine's programs.
    pub(crate) proc: &'a dyn Proc,
    /// The machine's root, under which a store path it prints is read.
    pub(crate) root: &'a Path,
}

impl Nix<'_> {
    /// Returns the attribute `locket` of the flake in `directory`, which nix evaluates once:
    /// each locket's file and each host's configuration.
    ///
    /// # Errors
    ///
    /// Returns the error of nix, or [`Error::Printed`] where what it prints does not parse.
    pub(crate) async fn evaluate(self, directory: &Path) -> Result<Printed, Error> {
        let flake = format!("{}#locket", directory.display());
        self.json(nix(["eval", "--json", flake.as_str()])).await
    }

    /// Returns each locket's file of the flake in `directory`, as nix reads it, and evaluates
    /// no host.
    ///
    /// # Errors
    ///
    /// As [`Nix::evaluate`].
    pub(crate) async fn lockets(self, directory: &Path) -> Result<BTreeMap<String, Read>, Error> {
        let flake = format!("{}#locket.lockets", directory.display());
        self.json(nix(["eval", "--json", flake.as_str()])).await
    }

    /// Returns the app of `source`: its flake locked to the revision its reference names now,
    /// the output and derivation of its package `default` on its platform, and the world and the
    /// `component.toml` of its source in the store.
    ///
    /// # Errors
    ///
    /// Returns the error of nix, [`Error::Printed`] where what it prints does not parse, and
    /// [`Error::World`] where the source states no one world.
    pub(crate) async fn app(self, source: &Source) -> Result<Flake, Error> {
        /// What `nix flake metadata --json` prints that the command reads.
        #[derive(Deserialize)]
        struct Metadata {
            url: String,
        }
        /// What `nix flake prefetch --json` prints that the command reads.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Prefetched {
            store_path: String,
        }
        let reference = source.reference.as_str();
        let metadata: Metadata = self
            .json(nix(["flake", "metadata", "--json", reference]))
            .await?;
        let locked = metadata.url;
        let package = format!("{locked}#packages.{}.default", source.platform);
        let raw =
            |attribute: &str| nix(["eval", "--raw", format!("{package}.{attribute}").as_str()]);
        let derivation = self.path(raw("drvPath")).await?;
        let path = self.path(raw("outPath")).await?;
        let prefetched: Prefetched = self
            .json(nix(["flake", "prefetch", "--json", locked.as_str()]))
            .await?;
        let relative = Path::new(&prefetched.store_path);
        let directory = &self
            .root
            .join(relative.strip_prefix("/").unwrap_or(relative));
        let world = release::world(directory).map_err(|source| Error::World {
            reference: reference.to_owned(),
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
            locked,
            built: Built {
                path,
                derivation: Derivation {
                    path: derivation,
                    platform: source.platform,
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
    /// Returns the error of nix, or [`Error::Printed`] for a line that is no store path.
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

    /// Returns `paths` of this machine's store, each after the paths it refers to, as
    /// `nix-store --export` writes them: a stream that ends with an error where the program
    /// exits unsuccessfully.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Run`] where the program does not start.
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
    /// Returns the error of nix, or [`Error::Printed`] where it prints no store path.
    pub(crate) async fn build(self, derivation: &Derivation) -> Result<StorePath, Error> {
        let output = format!("{}^out", derivation.path);
        let command = nix(["build", "--no-link", "--print-out-paths", output.as_str()]);
        self.path(command).await
    }

    /// Realises the base image of `platform` of the release `flake`, its package `image`, in this
    /// machine's store, and returns its directory.
    ///
    /// # Errors
    ///
    /// Returns the error of nix, or [`Error::Printed`] where it prints no store path.
    pub(crate) async fn image(self, flake: &str, platform: Platform) -> Result<StorePath, Error> {
        let installable = format!("{flake}#packages.{platform}.image");
        let command = nix([
            "build",
            "--no-link",
            "--print-out-paths",
            installable.as_str(),
        ]);
        self.path(command).await
    }

    /// Locks again the inputs `inputs` of the flake in `directory`, every input where it is
    /// empty.
    ///
    /// # Errors
    ///
    /// Returns the error of nix.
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

    /// Returns what `command` prints, parsed as JSON.
    async fn json<T: DeserializeOwned>(self, command: Command) -> Result<T, Error> {
        let shown = shown(&command);
        let printed = self.run(command, &[]).await?;
        serde_json::from_slice(&printed).map_err(|_| Error::Printed {
            command: shown,
            what: "JSON of its kind",
            printed: String::from_utf8_lossy(&printed).into_owned(),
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

    /// Runs `command` to its end, `input` written to its standard input; returns what it wrote
    /// to standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Run`] where it does not start, and [`Error::Exited`] where it exits
    /// unsuccessfully, with the last lines it wrote to standard error.
    pub(crate) async fn run(self, command: Command, input: &[u8]) -> Result<Vec<u8>, Error> {
        run(self.proc, command, input).await
    }
}

/// Runs `command` through `proc` to its end, `input` written to its standard input; returns what
/// it wrote to standard output.
///
/// # Errors
///
/// As [`Nix::run`].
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
        return Err(Error::Exited {
            command: shown,
            status,
            stderr: last(&err),
        });
    }
    fed.map_err(failed)?;
    read.map_err(failed)?;
    Ok(out)
}

/// Returns the last [`LINES`] lines of `written` that hold anything.
fn last(written: &[u8]) -> String {
    let written = String::from_utf8_lossy(written);
    let lines: Vec<&str> = written
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(LINES)..].join("\n")
}

/// Returns `command` as a person reads it.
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

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use schema::declaration::Platform;

    use super::*;

    // An app is locked, its output and derivation evaluated on its platform, and its source
    // placed in the store; a store path is built of a derivation's `out`.
    #[test]
    fn nix_is_asked_with_its_own_commands() {
        let shown: Vec<String> = [
            nix(["eval", "--json", "/locket#locket"]),
            nix([
                "eval",
                "--raw",
                "github:o/site/0c7#packages.aarch64-linux.default.drvPath",
            ]),
            program(
                "nix-store",
                ["--query", "--requisites", "/nix/store/a-b.drv"].map(str::to_owned),
            ),
        ]
        .iter()
        .map(shown)
        .collect();
        expect![[r#"
            [
                "nix --extra-experimental-features nix-command flakes eval --json /locket#locket",
                "nix --extra-experimental-features nix-command flakes eval --raw github:o/site/0c7#packages.aarch64-linux.default.drvPath",
                "nix-store --query --requisites /nix/store/a-b.drv",
            ]
        "#]]
        .assert_debug_eq(&shown);
        assert_eq!(Platform::Aarch64Linux.to_string(), "aarch64-linux");
    }

    #[test]
    fn a_failure_carries_the_last_lines_of_standard_error() {
        let written = (1..=12)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        assert_eq!(last(written.as_bytes()).lines().next(), Some("line 3"));
    }
}
