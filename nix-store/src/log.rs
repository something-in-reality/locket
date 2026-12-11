//! nix's command line, and its standard error under `--log-format internal-json`, read a line at
//! a time: what a build reports as it runs, and what a failure reports.
//!
//! nix writes each event as `@nix ` and a JSON object: an activity starts and stops, a result is
//! reported of an activity, and a message is written at a verbosity level. Any other line is
//! another program's.

use std::collections::{HashMap, VecDeque};
use std::fmt;

use locket::Process;
use locket::proc::proc::Command;
use serde::Deserialize;
use wit_bindgen::{FutureReader, JoinHandle, StreamReader, StreamResult};

use crate::{Error, Result};
use locket::schema::nix::Exited;

/// The prefix of each line of nix's events.
const PREFIX: &str = "@nix ";

/// How many lines [`Log::cause`] holds.
pub const LINES: usize = 25;

/// nix's `ActivityType` of a realisation's builds, whose progress is reported.
const BUILDS: u64 = 104;

/// nix's `ResultType` of a line of a build's log.
const BUILD_LOG_LINE: u64 = 101;

/// nix's `ResultType` of an activity's progress.
const PROGRESS: u64 = 105;

/// nix's `ResultType` of a line of a post-build hook's log.
const POST_BUILD_LOG_LINE: u64 = 107;

/// One event of nix's log.
#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Event {
    /// An activity of the type `kind` began.
    Start {
        id: u64,
        #[serde(rename = "type")]
        kind: u64,
    },
    /// An activity ended.
    Stop { id: u64 },
    /// An activity reported a result of the type `kind`.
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

/// The progress of a realisation's builds, as nix's worker reports it: `done` of `expected`
/// built, `running` and `failed`.
///
/// `expected` counts every derivation the realisation builds, `done` included, and grows as the
/// worker finds more to build.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Builds {
    /// The derivations built.
    pub done: u64,
    /// The derivations to build in all.
    pub expected: u64,
    /// The derivations building.
    pub running: u64,
    /// The derivations that failed to build.
    pub failed: u64,
}

/// What a build reports as it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Building {
    /// The progress of the realisation's builds.
    Progress(Builds),
    /// A line of a build's log, as the builder printed it.
    Line(String),
}

/// One program's standard error, read a line at a time.
#[derive(Debug, Default)]
pub struct Log {
    /// The type of each activity running, by its id.
    activities: HashMap<u64, u64>,
    /// The last [`LINES`] of nix's error messages, stripped of styling, and of the lines that are
    /// none of nix's events.
    cause: VecDeque<String>,
}

impl Log {
    /// Reads `line`, and returns what it reports of a build.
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

    /// Returns what a failure reports, one per line: the last [`LINES`] of nix's error messages
    /// and of the lines that are none of nix's events, in order.
    pub fn cause(&self) -> String {
        let lines: Vec<&str> = self.cause.iter().map(String::as_str).collect();
        lines.join("\n")
    }

    /// Keeps `line` among the last [`LINES`] a failure reports.
    fn report(&mut self, line: String) {
        if self.cause.len() == LINES {
            self.cause.pop_front();
        }
        self.cause.push_back(line);
    }
}

/// The program nix.
pub const NIX: &str = "nix";

/// The bytes one read of standard error asks for.
const READ: usize = 64 * 1024;

/// Returns the command that runs [`NIX`] with `arguments`, its feature `nix-command` enabled and
/// its log written as `internal-json`, which a [`Child`] reads.
pub fn nix(arguments: impl IntoIterator<Item = String>) -> Command {
    let options = [
        "--extra-experimental-features",
        "nix-command",
        "--log-format",
        "internal-json",
    ];
    Command::new(NIX, options.map(str::to_owned).into_iter().chain(arguments))
}

/// A program running: its standard error read a line at a time as nix's [`Log`]. Its standard
/// output is its caller's, handed back as it starts.
pub struct Child {
    program: String,
    /// Its standard error; `None` once it ends.
    stderr: Option<StreamReader<u8>>,
    /// The bytes of standard error read and not yet a line.
    read: Vec<u8>,
    log: Log,
    status: FutureReader<i32>,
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
    /// Starts `command`, its standard input closed; returns it and its standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where the program does not start: the component's grant does
    /// not name it, or `proc` refuses it now.
    pub async fn start(command: Command) -> Result<(Child, StreamReader<u8>)> {
        Ok(Child::of(Process::start(command).await?))
    }

    /// Starts `command`, its standard input `stdin`; returns it and its standard output.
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

    /// Returns `process` read as nix's log, and its standard output.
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

    /// Returns the next thing its standard error reports of a build; `None` once it ends.
    pub async fn next(&mut self) -> Option<Building> {
        loop {
            let line = self.line().await?;
            if let Some(building) = self.log.read(&line) {
                return Some(building);
            }
        }
    }

    /// Waits for it to exit, reading the rest of its standard error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`] with what its standard error reported last where it exits with
    /// a status other than 0.
    pub async fn wait(mut self) -> Result<()> {
        while self.next().await.is_some() {}
        let status = self.status.await;
        if status == 0 {
            return Ok(());
        }
        Err(Error::Exited(Exited {
            program: self.program,
            status,
            output: self.log.cause(),
        }))
    }

    /// Returns the next line of its standard error, without its line ending; `None` once it
    /// ends.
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

/// Runs the nix command `command` to its exit, its standard input closed, and returns its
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
