//! nix's command line, and its standard error under `--log-format internal-json`, read one line
//! at a time for the progress a build reports and the cause a failure reports; and the last
//! lines of a file in [`LOGS`], to which a unit or job of a switch writes its output ([`last`]).
//!
//! nix writes each event as `@nix ` followed by a JSON object. An event starts or stops an
//! activity, reports a result of an activity, or writes a message at a verbosity level. Any
//! other line comes from another program.

use std::collections::{HashMap, VecDeque};
use std::fmt;

use locket::Process;
use locket::proc::Command;
use serde::Deserialize;
use wit_bindgen::{FutureReader, JoinHandle, StreamReader, StreamResult};

use crate::{Error, Result};
use locket::schema::kernel::Exit;
use locket::schema::nix::Exited;

/// The prefix of each line that contains a nix event.
const PREFIX: &str = "@nix ";

/// The number of lines [`Log::cause`] keeps, and [`last`] returns.
pub const LINES: usize = 25;

/// The directory to which a switch's units and jobs write their output, one file each; the grant
/// of a component that reads them allows reading it, and the host's module creates it.
pub const LOGS: &str = "/var/log/locket";

/// nix's `ActivityType` for a realisation's builds, whose progress is reported.
const BUILDS: u64 = 104;

/// nix's `ResultType` for a line of a build's log.
const BUILD_LOG_LINE: u64 = 101;

/// nix's `ResultType` for an activity's progress.
const PROGRESS: u64 = 105;

/// nix's `ResultType` for a line of a post-build hook's log.
const POST_BUILD_LOG_LINE: u64 = 107;

/// An event in nix's log.
#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Event {
    /// An activity of type `kind` started.
    Start {
        id: u64,
        #[serde(rename = "type")]
        kind: u64,
    },
    /// An activity ended.
    Stop { id: u64 },
    /// An activity reported a result of type `kind`.
    Result {
        id: u64,
        #[serde(rename = "type")]
        kind: u64,
        #[serde(default)]
        fields: Vec<Field>,
    },
    /// A message at a verbosity level, 0 for an error.
    Msg { level: u8, msg: String },
    /// Any other action.
    #[serde(other)]
    Unknown,
}

/// A field of a result: an integer or a string.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Field {
    Integer(u64),
    Text(String),
}

/// The progress of a realisation's builds, as reported by nix's worker: `done` of `expected`
/// built, plus the number `running` and `failed`.
///
/// `expected` counts every derivation the realisation builds, including those `done`, and grows
/// as the worker finds more to build.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Builds {
    /// The number of derivations built.
    pub done: u64,
    /// The total number of derivations to build.
    pub expected: u64,
    /// The number of derivations building.
    pub running: u64,
    /// The number of derivations that failed to build.
    pub failed: u64,
}

/// A report from a running build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Building {
    /// The progress of the realisation's builds.
    Progress(Builds),
    /// A line of a build's log, as the builder printed it.
    Line(String),
}

/// A program's standard error, read one line at a time.
#[derive(Debug, Default)]
pub struct Log {
    /// The type of each running activity, by id.
    activities: HashMap<u64, u64>,
    /// The last [`LINES`] lines that are either nix error messages, with styling stripped, or
    /// not nix events.
    cause: VecDeque<String>,
}

impl Log {
    /// Reads `line`, and returns the build report it contains, if any.
    pub fn read(&mut self, line: &str) -> Option<Building> {
        let event = line
            .strip_prefix(PREFIX)
            .and_then(|json| serde_json::from_str(json).ok());
        let Some(event) = event else {
            if !line.is_empty() {
                self.report(line.to_owned());
            }
            return None;
        };
        match event {
            Event::Start { id, kind } => {
                self.activities.insert(id, kind);
                None
            }
            Event::Stop { id } => {
                self.activities.remove(&id);
                None
            }
            Event::Result {
                id,
                kind: PROGRESS,
                fields,
            } if self.activities.get(&id) == Some(&BUILDS) => match fields.as_slice() {
                [
                    Field::Integer(done),
                    Field::Integer(expected),
                    Field::Integer(running),
                    Field::Integer(failed),
                ] => Some(Building::Progress(Builds {
                    done: *done,
                    expected: *expected,
                    running: *running,
                    failed: *failed,
                })),
                _ => None,
            },
            Event::Result {
                kind: BUILD_LOG_LINE | POST_BUILD_LOG_LINE,
                fields,
                ..
            } => match <[Field; 1]>::try_from(fields) {
                Ok([Field::Text(line)]) => Some(Building::Line(line)),
                _ => None,
            },
            Event::Msg { level: 0, msg } => {
                self.report(anstream::adapter::strip_str(&msg).to_string());
                None
            }
            Event::Result { .. } | Event::Msg { .. } | Event::Unknown => None,
        }
    }

    /// Returns the cause to report for a failure: the last [`LINES`] lines that are nix error
    /// messages or not nix events, in order, one per line.
    pub fn cause(&self) -> String {
        let lines: Vec<&str> = self.cause.iter().map(String::as_str).collect();
        lines.join("\n")
    }

    /// Adds `line` to the last [`LINES`] lines reported for a failure.
    fn report(&mut self, line: String) {
        if self.cause.len() == LINES {
            self.cause.pop_front();
        }
        self.cause.push_back(line);
    }
}

/// The program nix.
pub const NIX: &str = "nix";

/// The number of bytes requested by each read of standard error.
const READ: usize = 64 * 1024;

/// Returns the command that runs [`NIX`] with `arguments`, with the `nix-command` feature
/// enabled and the log written as `internal-json`, which a [`Child`] reads.
pub fn nix(arguments: impl IntoIterator<Item = String>) -> Command {
    let options = [
        "--extra-experimental-features",
        "nix-command",
        "--log-format",
        "internal-json",
    ];
    Command::new(NIX, options.map(str::to_owned).into_iter().chain(arguments))
}

/// A running program whose standard error is read one line at a time as nix's [`Log`]. Its
/// standard output is returned to the caller when it starts.
pub struct Child {
    program: String,
    /// The program's standard error; `None` once it ends.
    stderr: Option<StreamReader<u8>>,
    /// The bytes of standard error read but not yet forming a complete line.
    read: Vec<u8>,
    log: Log,
    status: FutureReader<Exit>,
}

impl fmt::Debug for Child {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Child")
            .field("program", &self.program)
            .field("log", &self.log)
            .finish_non_exhaustive()
    }
}

impl Child {
    /// Starts `command` with standard input closed, and returns the child and its standard
    /// output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] if the program does not start because the component's grant
    /// does not name it, or `proc` currently rejects it.
    pub async fn start(command: Command) -> Result<(Child, StreamReader<u8>)> {
        Ok(Child::of(Process::start(command).await?))
    }

    /// Starts `command` with `stdin` as standard input, and returns the child and its standard
    /// output.
    ///
    /// # Errors
    ///
    /// As [`Child::start`].
    pub async fn fed(
        command: Command,
        stdin: StreamReader<u8>,
    ) -> Result<(Child, StreamReader<u8>)> {
        Ok(Child::of(Process::fed(command, stdin).await?))
    }

    /// Returns a child that reads the standard error of `process` as nix's log, and the
    /// process's standard output.
    fn of(process: Process) -> (Child, StreamReader<u8>) {
        let Process {
            program,
            stdout,
            stderr,
            status,
        } = process;
        let child = Child {
            program,
            stderr: Some(stderr),
            read: Vec::new(),
            log: Log::default(),
            status,
        };
        (child, stdout)
    }

    /// Returns the next build report from standard error, or `None` once it ends.
    pub async fn next(&mut self) -> Option<Building> {
        loop {
            let line = self.line().await?;
            if let Some(building) = self.log.read(&line) {
                return Some(building);
            }
        }
    }

    /// Waits for the program to exit, reading the rest of its standard error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`], with the last lines reported on standard error, if the program
    /// does not exit with status 0.
    pub async fn wait(mut self) -> Result<()> {
        while self.next().await.is_some() {}
        let status = self.status.await;
        if status.success() {
            return Ok(());
        }
        Err(Error::Exited(Exited {
            program: self.program,
            status,
            output: self.log.cause(),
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
    let (child, stdout) = Child::start(command).await?;
    let stdout: JoinHandle<Vec<u8>> = wit_bindgen::spawn_local(stdout.collect());
    child.wait().await?;
    Ok(stdout.await.unwrap_or_default())
}

/// Returns the last [`LINES`] lines of the file `name` in [`LOGS`] that are not blank, one per
/// line, or an empty string if there is no such file.
///
/// # Errors
///
/// Returns [`Error::Locket`] if the component has no grant to read [`LOGS`], or the file cannot
/// be read.
pub async fn last(name: &str) -> Result<String> {
    let written = locket::filesystem::read(LOGS, name).await?;
    let written = String::from_utf8_lossy(written.as_deref().unwrap_or_default());
    let lines: Vec<&str> = (written.lines())
        .filter(|line| !line.trim().is_empty())
        .collect();
    Ok(lines[lines.len().saturating_sub(LINES)..].join("\n"))
}
