//! Runs the `nix` command, following its structured log on standard error onto `tracing`.

use std::process::Stdio;

use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

use crate::error::{Error, Result};
use crate::log::Log;

/// The experimental features evaluation and flakes need.
const FLAKES: &str = "nix-command flakes";

/// The experimental feature of the `nix` command's subcommands alone, which `nix daemon` and
/// `nix path-info` need.
pub(crate) const NIX_COMMAND: &str = "nix-command";

/// The option refusing import-from-derivation, so evaluation builds nothing.
pub(crate) const NO_IMPORT_FROM_DERIVATION: [&str; 3] =
    ["--option", "allow-import-from-derivation", "false"];

/// How much of a document [`Error::Json`] quotes, in characters.
const QUOTED: usize = 256;

/// What a run printed on standard output, with the command line that printed it.
#[derive(Debug)]
pub(crate) struct Output {
    command: String,
    stdout: Vec<u8>,
}

impl Output {
    /// Reads the output as a JSON document.
    pub(crate) fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.stdout).map_err(|source| Error::Json {
            command: self.command.clone(),
            document: String::from_utf8_lossy(&self.stdout)
                .chars()
                .take(QUOTED)
                .collect(),
            source,
        })
    }
}

/// Returns the `nix` command with the experimental `features` enabled.
pub(crate) fn with_features(features: &str) -> std::process::Command {
    let mut command = std::process::Command::new("nix");
    command.args(["--extra-experimental-features", features]);
    command
}

/// Returns the `nix` command with flakes enabled and its structured log on standard error.
pub(crate) fn nix() -> Command {
    let mut command = Command::from(with_features(FLAKES));
    command.args(["--log-format", "internal-json"]);
    command
}

/// Runs `command` with `stdin` on its standard input and returns its standard output.
///
/// The child is killed when the returned future is dropped.
pub(crate) async fn run(command: &mut Command, stdin: &[u8]) -> Result<Output> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let line = format!("{:?}", command.as_std());
    let io = |source| Error::Io {
        action: "run",
        subject: line.clone(),
        source,
    };
    let mut child = command.spawn().map_err(io)?;
    let mut input = child.stdin.take().expect("standard input is piped");
    let mut stdout = child.stdout.take().expect("standard output is piped");
    let stderr = child.stderr.take().expect("standard error is piped");
    let mut log = Log::new();
    let mut printed = Vec::new();
    let write = async move {
        input.write_all(stdin).await?;
        input.shutdown().await
    };
    let (written, read, followed) =
        tokio::join!(write, stdout.read_to_end(&mut printed), log.follow(stderr));
    let status = child.wait().await.map_err(io)?;
    if !status.success() {
        return Err(Error::Exit {
            command: line,
            status,
            message: log.message(),
        });
    }
    written.map_err(io)?;
    read.map_err(io)?;
    followed.map_err(io)?;
    Ok(Output {
        command: line,
        stdout: printed,
    })
}
