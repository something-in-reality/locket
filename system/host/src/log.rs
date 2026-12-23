//! nix's command line, and its standard error under `--log-format internal-json`, read one line
//! at a time for the cause a failure reports; and the last lines of a file in [`LOGS`], to which a
//! unit or job of a switch writes its output ([`last`]).
//!
//! nix writes each event as `@nix ` followed by a JSON object. A message at the error level is
//! part of a failure's cause, as is any line that is not an event, which comes from another
//! program; every other event is skipped.

use std::collections::VecDeque;
use std::fmt;

use locket::Command;
use locket::Process;
use serde::Deserialize;
use wit_bindgen::{FutureReader, StreamReader, StreamResult};

use crate::{Error, Result};
use locket::schema::kernel::Exit;
use locket::schema::nix::{Exited, LINES, tail};

/// The prefix of each line that contains a nix event.
const PREFIX: &str = "@nix ";

/// The directory to which a switch's units and jobs write their output, one file each, which a
/// component that is `root` reads; the host's module creates it.
pub const LOGS: &str = "/var/log/locket";

/// An event in nix's log.
#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Event {
    /// A message at a verbosity level, 0 for an error.
    Msg { level: u8, msg: String },
    /// Any other action.
    #[serde(other)]
    Other,
}

/// Returns the part of a failure's cause that the line `line` of nix's standard error is: an
/// error message, with its styling stripped, or a line that is not a nix event. Returns `None`
/// for any other line.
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

/// The program nix.
pub const NIX: &str = "nix";

/// The number of bytes requested by each read of standard error.
const READ: usize = 64 * 1024;

/// The options of every command of [`NIX`]: the feature `nix-command`, and the log written as
/// `internal-json`, which a [`Child`] reads.
pub(crate) const NIX_OPTIONS: [&str; 4] = [
    "--extra-experimental-features",
    "nix-command",
    "--log-format",
    "internal-json",
];

/// Returns the command that runs [`NIX`] with `NIX_OPTIONS` and `arguments`.
pub fn nix(arguments: impl IntoIterator<Item = impl Into<String>>) -> Command {
    let arguments = arguments.into_iter().map(Into::into);
    Command::new(
        NIX,
        NIX_OPTIONS.map(String::from).into_iter().chain(arguments),
    )
}

/// A running program whose standard error is read one line at a time as nix's log, for the cause
/// of its failure. Its standard output is returned to the caller when it starts.
pub struct Child {
    program: String,
    /// The program's standard error; `None` once it ends.
    stderr: Option<StreamReader<u8>>,
    /// The bytes of standard error read but not yet forming a complete line.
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
    /// Starts `command` with `stdin` as its standard input, or with it closed where `stdin` is
    /// `None`, and returns the child and its standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] if the program does not start, or `proc` currently rejects it.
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

    /// Waits for the program to exit, reading its standard error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`], with the last lines of its cause ([`tail`]), if the program does
    /// not exit with status 0.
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

    /// Returns the next line of standard error without its line ending, or `None` once it ends.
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

/// Runs the nix command `command` until it exits, with standard input closed, and returns its
/// standard output.
///
/// # Errors
///
/// As [`Child::start`] and [`Child::wait`].
pub async fn output(command: Command) -> Result<Vec<u8>> {
    let (child, stdout) = Child::start(command, None).await?;
    let (stdout, waited) = futures::join!(stdout.collect(), child.wait());
    waited?;
    Ok(stdout)
}

/// Returns the last lines of the file `name` in [`LOGS`] ([`tail`]), or an empty string if there is
/// no such file.
///
/// # Errors
///
/// Returns [`Error::Locket`] if the component is not `root`, or the file
/// cannot be read.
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
        for (line, expected) in [
            (
                r#"@nix {"action":"msg","level":0,"msg":"\u001b[31;1merror:\u001b[0m no such path"}"#,
                Some("error: no such path"),
            ),
            (
                r#"@nix {"action":"msg","level":1,"msg":"warning: a dirty tree"}"#,
                None,
            ),
            (
                r#"@nix {"action":"start","id":1,"level":3,"text":"building","type":105}"#,
                None,
            ),
            (r#"@nix {"action":"stop","id":1}"#, None),
            (
                "cc: error: no input files",
                Some("cc: error: no input files"),
            ),
            ("@nix but no event", Some("@nix but no event")),
            ("", None),
        ] {
            assert_eq!(cause(line).as_deref(), expected, "{line}");
        }
    }
}
