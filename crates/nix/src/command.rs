//! Runs the nix command: standard output is its answer, and standard error is its structured log,
//! followed onto `tracing` as it arrives.

use std::borrow::Cow;
use std::process::Stdio;

use serde::de::DeserializeOwned;
use tokio::io::AsyncReadExt as _;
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

/// What a run printed on standard output, with the command line that printed it.
#[derive(Debug)]
pub(crate) struct Printed {
    command: String,
    stdout: Vec<u8>,
}

impl Printed {
    /// Returns the output as text.
    pub(crate) fn text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.stdout)
    }

    /// Reads the output as a JSON document.
    pub(crate) fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.stdout).map_err(|source| Error::Json {
            command: self.command.clone(),
            source,
        })
    }
}

/// Returns the `nix` command with the flags every run carries, ready for a verb's arguments.
pub(crate) fn nix() -> Command {
    let mut command = Command::new("nix");
    command.args(FLAGS);
    command
}

/// Runs `command`, following its log as it arrives, and returns what it printed on standard
/// output.
///
/// The child is killed when the returned future is dropped.
pub(crate) async fn run(command: &mut Command) -> Result<Printed> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let line = describe(command.as_std());
    let io = |source| Error::Io {
        command: line.clone(),
        source,
    };
    let mut child = command.spawn().map_err(io)?;
    let mut stdout = child.stdout.take().expect("standard output is piped");
    let stderr = child.stderr.take().expect("standard error is piped");
    let mut log = Log::new();
    let mut printed = Vec::new();
    let (read, followed) = tokio::join!(stdout.read_to_end(&mut printed), log.follow(stderr));
    read.map_err(io)?;
    followed.map_err(io)?;
    let status = child.wait().await.map_err(io)?;
    if !status.success() {
        return Err(Error::Nix {
            command: line,
            status,
            message: log.errors(),
        });
    }
    Ok(Printed {
        command: line,
        stdout: printed,
    })
}

/// Returns the command line as an error names it: each part quoted.
fn describe(command: &std::process::Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|part| format!("{:?}", part.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ")
}
