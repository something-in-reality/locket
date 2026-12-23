//! nix's command line, and its standard error under `--log-format internal-json`: a line for each
//! event, `@nix ` and a JSON object, and between them the lines of other programs.

use std::collections::VecDeque;
use std::fmt;

use locket::Command;
use locket::Process;
use serde::Deserialize;
use wit_bindgen::{FutureReader, StreamReader, StreamResult};

use crate::{Error, Result};
use locket::schema::kernel::Exit;
use locket::schema::nix::{Exited, LINES, tail};

const PREFIX: &str = "@nix ";

/// The directory with a file of the output of each unit or job of a switch. The host's module
/// creates it.
pub const LOGS: &str = "/var/log/locket";

/// An event in nix's log. A message of level 0 is an error.
#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Event {
    Msg {
        level: u8,
        msg: String,
    },
    #[serde(other)]
    Other,
}

/// Returns what the line `line` of nix's standard error says of the cause of a failure: an error of
/// nix's, without its styling, or a line of another program.
fn cause(line: &str) -> Option<String> {
    let event = line
        .strip_prefix(PREFIX)
        .and_then(|json| serde_json::from_str(json).ok());
    match event {
        Some(Event::Msg { level: 0, msg }) => Some(anstream::adapter::strip_str(&msg).to_string()),
        Some(Event::Msg { .. } | Event::Other) => None,
        None => (!line.is_empty()).then(|| line.to_owned()),
    }
}

pub const NIX: &str = "nix";

const READ: usize = 64 * 1024;

pub(crate) const NIX_OPTIONS: [&str; 4] = [
    "--extra-experimental-features",
    "nix-command",
    "--log-format",
    "internal-json",
];

/// Returns the command that runs nix with `arguments`.
pub fn nix(arguments: impl IntoIterator<Item = impl Into<String>>) -> Command {
    let arguments = arguments.into_iter().map(Into::into);
    Command::new(
        NIX,
        NIX_OPTIONS.map(String::from).into_iter().chain(arguments),
    )
}

/// A running program whose standard error is read as nix's log, for the cause of its failure.
pub struct Child {
    program: String,
    stderr: Option<StreamReader<u8>>,
    read: Vec<u8>,
    status: FutureReader<locket::schema::Result<Exit>>,
}

impl fmt::Debug for Child {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Child")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl Child {
    /// Starts `command`, with its standard input closed if `stdin` is `None`, and returns it and
    /// its standard output.
    pub async fn start(
        command: Command,
        stdin: Option<StreamReader<u8>>,
    ) -> Result<(Child, StreamReader<u8>)> {
        let (
            Process {
                program,
                stderr,
                status,
            },
            stdout,
        ) = Process::start(command, stdin).await?;
        let child = Child {
            program,
            stderr: Some(stderr),
            read: Vec::new(),
            status,
        };
        Ok((child, stdout))
    }

    /// Waits for the program to exit, and returns the last lines of the cause if it fails.
    pub async fn wait(mut self) -> Result<()> {
        let mut causes = VecDeque::with_capacity(LINES);
        while let Some(line) = self.line().await {
            if let Some(cause) = cause(&line) {
                if causes.len() == LINES {
                    causes.pop_front();
                }
                causes.push_back(cause);
            }
        }
        let status = self.status.await.map_err(locket::Error::from)?;
        if status.success() {
            return Ok(());
        }
        Err(Error::Exited(Exited {
            program: self.program,
            status,
            output: tail(causes.iter().map(String::as_str)),
        }))
    }

    async fn line(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.read.iter().position(|&byte| byte == b'\n') {
                let line: Vec<u8> = self.read.drain(..=end).collect();
                return Some(String::from_utf8_lossy(&line[..end]).into_owned());
            }
            let Some(stderr) = &mut self.stderr else {
                let rest = std::mem::take(&mut self.read);
                return (!rest.is_empty()).then(|| String::from_utf8_lossy(&rest).into_owned());
            };
            let (result, chunk) = stderr.read(Vec::with_capacity(READ)).await;
            self.read.extend_from_slice(&chunk);
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                self.stderr = None;
            }
        }
    }
}

/// Runs `command` until it exits, and returns its standard output.
pub async fn output(command: Command) -> Result<Vec<u8>> {
    let (child, stdout) = Child::start(command, None).await?;
    let (stdout, waited) = futures::join!(stdout.collect(), child.wait());
    waited?;
    Ok(stdout)
}

/// Returns the last lines of the file `name` in [`LOGS`], and none if there is no such file.
pub async fn last(name: &str) -> Result<String> {
    let written = locket::filesystem::read(LOGS, name).await?;
    let written = String::from_utf8_lossy(written.as_deref().unwrap_or_default());
    Ok(tail(written.lines()))
}

#[cfg(test)]
mod tests {
    use super::cause;

    #[test]
    fn a_failures_cause_is_nixs_errors_and_what_other_programs_write() {
        let error =
            r#"@nix {"action":"msg","level":0,"msg":"\u001b[31;1merror:\u001b[0m no path"}"#;
        assert_eq!(cause(error).as_deref(), Some("error: no path"));
        let another = "cc: error: no input files";
        assert_eq!(cause(another).as_deref(), Some(another));
        for line in [
            r#"@nix {"action":"msg","level":1,"msg":"warning: a dirty tree"}"#,
            r#"@nix {"action":"start","id":1,"level":3,"text":"building","type":105}"#,
        ] {
            assert_eq!(cause(line), None, "{line}");
        }
    }
}
