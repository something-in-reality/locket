use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use futures::stream::BoxStream;
use manifest::{Locket, Printed};
use schema::nix::Exited;
use schema::programs::Command;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::io::AsyncReadExt as _;
use unsafe_::Process;

use crate::Machine;
use crate::files::Directory;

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
    /// The file that nix built.
    #[error("failed to read `{}`", path.display())]
    Unread {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to parse `{}`", path.display())]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Nix<'a> {
    pub(crate) machine: &'a Machine,
}

impl Nix<'_> {
    /// Returns the locket of `directory`, or `None` if a release of another format evaluated it.
    pub(crate) async fn evaluate(
        self,
        directory: &Directory,
        format: u32,
    ) -> Result<Option<Printed>, Error> {
        #[derive(Deserialize)]
        struct Release {
            format: u32,
        }
        let printed = self.read(&directory.attribute()).await?;
        let release: Release = printed.parse()?;
        (release.format == format)
            .then(|| printed.parse())
            .transpose()
    }

    pub(crate) async fn locket(self, directory: &Directory) -> Result<Locket, Error> {
        let locket = format!("{}.locket", directory.attribute());
        self.read(&locket).await?.parse()
    }

    /// Returns the file that the flake's derivation `attribute` writes. nix remembers what a derivation
    /// evaluates to, so it answers at once while no file of the flake changes.
    async fn read(self, attribute: &str) -> Result<Written, Error> {
        let build = nix(["build", "--no-link", "--print-out-paths", attribute]);
        let path = self.run(build).await?;
        let path = PathBuf::from(String::from_utf8_lossy(&path).trim_end());
        match std::fs::read(self.machine.path(&path)) {
            Ok(json) => Ok(Written { path, json }),
            Err(source) => Err(Error::Unread { path, source }),
        }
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

/// A file of JSON that nix built.
struct Written {
    path: PathBuf,
    json: Vec<u8>,
}

impl Written {
    fn parse<T: DeserializeOwned>(&self) -> Result<T, Error> {
        serde_json::from_slice(&self.json).map_err(|source| Error::Json {
            path: self.path.clone(),
            source,
        })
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
