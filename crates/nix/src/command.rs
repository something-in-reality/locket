//! Runs the nix command: standard input is what a verb passes it, standard output is its answer,
//! and standard error is its structured log, followed onto `tracing` as it arrives.

use std::process::Stdio;

use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

use crate::error::{Error, Result};
use crate::log::Log;

/// The flags every run carries: the structured log, and the features its subcommands need.
const FLAGS: [&str; 4] = [
    "--log-format",
    "internal-json",
    "--extra-experimental-features",
    "nix-command flakes",
];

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

/// Returns the `nix` command with the flags every run carries, ready for a verb's arguments.
#[expect(
    clippy::disallowed_methods,
    reason = "the nix command is nix's own tool, and this crate is where nix is spawned"
)]
pub(crate) fn nix() -> Command {
    let mut command = Command::new("nix");
    command.args(FLAGS);
    command
}

/// Runs `command` with `stdin` on its standard input, following its log as it arrives, and returns
/// what it printed on standard output.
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
        command: line.clone(),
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
