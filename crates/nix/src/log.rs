//! nix's structured log, from `--log-format internal-json` or the daemon's frames, onto `tracing`.
//!
//! Each source yields [`Event`]s, mapped as follows:
//!
//! - An activity is a span under its parent, or under the operation's span. A build's activity is
//!   also an `info` event, `building '<derivation>'`.
//! - A result is an event in its activity's span: `info` for a build log line, else `trace`.
//! - A message is an event at its own level.
//! - Any other line is an event carrying the line.
//!
//! A [`Log`] keeps what a failure reports, and reads [`Building`]: the `Builds` activity's
//! progress.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::str::FromStr;

use serde::Deserialize;
use strum::{FromRepr, IntoStaticStr};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, BufReader};
use tracing::{Span, info, trace};

use crate::error::{Error, Result};

/// The prefix of every event line.
const PREFIX: &str = "@nix ";

/// How many of a build's log lines naming an error or a signal a failure reports.
const CAUSES: usize = 3;

/// The words that mark a build log line as carrying its error.
const CAUSE: [&str; 2] = ["error", "signal"];

/// One event of nix's structured log.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub(crate) enum Event {
    /// An activity began under `parent`, or at the root if `parent` is 0.
    Start {
        id: u64,
        #[serde(default)]
        parent: u64,
        level: u8,
        #[serde(rename = "type")]
        kind: ActivityType,
        text: String,
    },
    /// An activity ended.
    Stop { id: u64 },
    /// An activity reported a result.
    Result {
        id: u64,
        #[serde(rename = "type")]
        kind: ResultType,
        #[serde(default)]
        fields: Vec<Field>,
    },
    /// A message at a verbosity level.
    Msg { level: u8, msg: String },
    /// Any other action.
    #[serde(other)]
    Unknown,
}

/// nix's `ActivityType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, FromRepr, IntoStaticStr)]
#[serde(from = "u64")]
#[strum(serialize_all = "kebab-case")]
#[repr(u64)]
pub(crate) enum ActivityType {
    Unknown = 0,
    CopyPath = 100,
    FileTransfer = 101,
    Realise = 102,
    CopyPaths = 103,
    Builds = 104,
    Build = 105,
    OptimiseStore = 106,
    VerifyPaths = 107,
    Substitute = 108,
    QueryPathInfo = 109,
    PostBuildHook = 110,
    BuildWaiting = 111,
    FetchTree = 112,
}

impl From<u64> for ActivityType {
    /// Returns the activity type nix writes as `number`, or [`ActivityType::Unknown`].
    fn from(number: u64) -> Self {
        ActivityType::from_repr(number).unwrap_or(ActivityType::Unknown)
    }
}

/// nix's `ResultType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, FromRepr, IntoStaticStr)]
#[serde(from = "u64")]
#[strum(serialize_all = "kebab-case")]
#[repr(u64)]
pub(crate) enum ResultType {
    Unknown = 0,
    FileLinked = 100,
    BuildLogLine = 101,
    UntrustedPath = 102,
    CorruptedPath = 103,
    SetPhase = 104,
    Progress = 105,
    SetExpected = 106,
    PostBuildLogLine = 107,
    FetchStatus = 108,
}

impl From<u64> for ResultType {
    /// Returns the result type nix writes as `number`, or [`ResultType::Unknown`].
    fn from(number: u64) -> Self {
        ResultType::from_repr(number).unwrap_or(ResultType::Unknown)
    }
}

/// The progress of nix's `Builds` activity, the derivations one realisation builds, as nix's
/// worker reports it: `done` of `expected` built, `running` and `failed`.
///
/// `expected` counts every derivation the realisation builds, `done` included: it grows as the
/// worker finds more to build, and counts a build that just finished twice until the worker
/// retires its goal, so the last report of a realisation of one derivation is `1` of `2`.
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

/// What a build reports as it runs: the progress of nix's `Builds` activity, or a line of a
/// derivation's build log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Building {
    /// The `Builds` activity's progress.
    Progress(Builds),
    /// A line of a build log, as the builder printed it.
    Line(String),
}

/// A field of a result: an integer or a string.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub(crate) enum Field {
    Integer(u64),
    Text(String),
}

impl fmt::Debug for Field {
    /// Writes the integer, or the quoted string.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Field::Integer(integer) => write!(f, "{integer}"),
            Field::Text(text) => write!(f, "{text:?}"),
        }
    }
}

impl FromStr for Event {
    type Err = Error;

    /// Parses one line nix wrote: `@nix ` and a JSON object.
    fn from_str(line: &str) -> Result<Self> {
        line.strip_prefix(PREFIX)
            .and_then(|json| serde_json::from_str(json).ok())
            .ok_or_else(|| Error::value("an `@nix` event", line))
    }
}

/// Emits an event at nix's verbosity `level`: 0 error, 1 warn, 2-3 info, 4-5 debug, above trace.
macro_rules! event_at {
    ($level:expr, $($argument:tt)+) => {
        match $level {
            0 => tracing::error!($($argument)+),
            1 => tracing::warn!($($argument)+),
            2 | 3 => tracing::info!($($argument)+),
            4 | 5 => tracing::debug!($($argument)+),
            _ => tracing::trace!($($argument)+),
        }
    };
}

/// Returns a span at nix's verbosity `level`: up to 3 info, 4-5 debug, above trace.
macro_rules! span_at {
    ($level:expr, $($argument:tt)+) => {
        match $level {
            0..=3 => tracing::info_span!($($argument)+),
            4 | 5 => tracing::debug_span!($($argument)+),
            _ => tracing::trace_span!($($argument)+),
        }
    };
}

/// One operation's log, followed onto `tracing`.
#[derive(Debug)]
pub(crate) struct Log {
    /// The operation's span, parent of nix's root activities.
    root: Span,
    /// The type and span of each running activity.
    activities: HashMap<u64, (ActivityType, Span)>,
    /// nix's error messages and other programs' lines, in order, stripped of styling.
    reported: Vec<String>,
    /// The last [`CAUSES`] build log lines naming an error or a signal.
    causes: VecDeque<String>,
}

impl Log {
    /// Returns a log whose root activities sit under the current span.
    pub(crate) fn new() -> Self {
        Log {
            root: Span::current(),
            activities: HashMap::new(),
            reported: Vec::new(),
            causes: VecDeque::new(),
        }
    }

    /// Follows `stream`, nix's standard error, to its end.
    pub(crate) async fn follow(&mut self, stream: impl AsyncRead + Unpin) -> io::Result<()> {
        let mut lines = BufReader::new(stream).split(b'\n');
        while let Some(line) = lines.next_segment().await? {
            self.line(&String::from_utf8_lossy(&line));
        }
        Ok(())
    }

    /// Returns what a failure reports, one per line: nix's error messages and other programs'
    /// lines, then the last build log lines naming an error or a signal.
    pub(crate) fn message(&self) -> String {
        let lines = self.reported.iter().chain(&self.causes);
        lines.map(String::as_str).collect::<Vec<_>>().join("\n")
    }

    /// Maps one line onto `tracing`.
    fn line(&mut self, line: &str) {
        match line.parse::<Event>() {
            Ok(Event::Unknown) => trace!(parent: &self.root, "{line}"),
            Ok(event) => {
                self.event(event);
            }
            Err(_) => {
                info!(parent: &self.root, "{line}");
                self.reported.push(line.to_owned());
            }
        }
    }

    /// Maps one event onto `tracing`, and returns what it reports of a build: the `Builds`
    /// activity's progress, or a build log line.
    pub(crate) fn event(&mut self, event: Event) -> Option<Building> {
        match event {
            Event::Start {
                id,
                parent,
                level,
                kind,
                text,
            } => {
                let parent = self
                    .activities
                    .get(&parent)
                    .map_or(&self.root, |(_, span)| span);
                let activity: &'static str = kind.into();
                let span = span_at!(level, parent: parent, "nix", activity, text);
                if kind == ActivityType::Build {
                    info!(parent: &span, "{text}");
                }
                self.activities.insert(id, (kind, span));
            }
            Event::Stop { id } => {
                self.activities.remove(&id);
            }
            Event::Result { id, kind, fields } => {
                let (activity, span) = self
                    .activities
                    .get(&id)
                    .map_or((ActivityType::Unknown, &self.root), |(activity, span)| {
                        (*activity, span)
                    });
                if let (
                    ActivityType::Builds,
                    ResultType::Progress,
                    [
                        Field::Integer(done),
                        Field::Integer(expected),
                        Field::Integer(running),
                        Field::Integer(failed),
                    ],
                ) = (activity, kind, fields.as_slice())
                {
                    trace!(parent: span, done, expected, running, failed, "builds");
                    return Some(Building::Progress(Builds {
                        done: *done,
                        expected: *expected,
                        running: *running,
                        failed: *failed,
                    }));
                }
                if let (
                    ResultType::BuildLogLine | ResultType::PostBuildLogLine,
                    [Field::Text(line)],
                ) = (kind, fields.as_slice())
                {
                    info!(parent: span, "{line}");
                    if CAUSE.iter().any(|word| line.contains(word)) {
                        if self.causes.len() == CAUSES {
                            self.causes.pop_front();
                        }
                        self.causes.push_back(line.clone());
                    }
                    return Some(Building::Line(line.clone()));
                } else {
                    let result: &'static str = kind.into();
                    trace!(parent: span, result, ?fields);
                }
            }
            Event::Msg { level, msg } => {
                let text = anstream::adapter::strip_str(&msg).to_string();
                event_at!(level, parent: &self.root, "{text}");
                if level == 0 {
                    self.reported.push(text);
                }
            }
            Event::Unknown => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failing `nix build` of a one-line derivation under `--log-format internal-json`, as Nix
    /// 2.34.8 wrote it, with its repeated progress results thinned, and with a line from another
    /// program and an inbound-only action inserted before the error.
    const CAPTURED: &str = include_str!("../tests/build.log");

    /// The build activity's id in the capture.
    const BUILD: u64 = 222_019_744_432_135;

    #[test]
    fn captured_stream_parses_to_its_events() {
        let lines: Vec<&str> = CAPTURED.lines().collect();
        let events: Vec<Option<Event>> = lines.iter().map(|line| line.parse().ok()).collect();
        let count = |matches: fn(&Event) -> bool| {
            events
                .iter()
                .flatten()
                .filter(|event| matches(event))
                .count()
        };
        assert_eq!(lines.len(), 34);
        assert_eq!(count(|e| matches!(e, Event::Start { .. })), 7);
        assert_eq!(count(|e| matches!(e, Event::Stop { .. })), 7);
        assert_eq!(count(|e| matches!(e, Event::Result { .. })), 15);
        assert_eq!(count(|e| matches!(e, Event::Msg { .. })), 3);
        assert_eq!(count(|e| matches!(e, Event::Unknown)), 1);
        assert_eq!(events.iter().filter(|e| e.is_none()).count(), 1);
        assert!(events.contains(&Some(Event::Start {
            id: BUILD,
            parent: 0,
            level: 3,
            kind: ActivityType::Build,
            text:
                "building '/nix/store/7ivs6pay5p8878wmv7m9y1qxlap9jxxx-locket-capture.drv'".into(),
        })));
        assert!(events.contains(&Some(Event::Result {
            id: BUILD,
            kind: ResultType::BuildLogLine,
            fields: vec![Field::Text("building 1790850874597165000".into())],
        })));
        let Some(Some(Event::Msg { level: 0, msg })) = events.last() else {
            panic!("expected the error last, found {:?}", events.last());
        };
        let message = anstream::adapter::strip_str(msg).to_string();
        assert!(
            message.starts_with(
                "error: Cannot build '/nix/store/7ivs6pay5p8878wmv7m9y1qxlap9jxxx-locket-capture.drv'.\n       Reason: builder failed with exit code 1."
            ),
            "{message}"
        );
    }

    // Each build log line of the captured build is reported as a line, in order.
    #[test]
    fn a_build_reports_its_log_lines() {
        let mut log = Log::new();
        let reported: Vec<Building> = CAPTURED
            .lines()
            .filter_map(|line| line.parse::<Event>().ok())
            .filter_map(|event| log.event(event))
            .collect();
        let lines: Vec<&str> = reported
            .iter()
            .filter_map(|building| match building {
                Building::Line(line) => Some(line.as_str()),
                Building::Progress(_) => None,
            })
            .collect();
        assert_eq!(lines.first(), Some(&"building 1790850874597165000"));
    }

    // A failure reports the line another program wrote, then the error nix logged.
    #[test]
    fn failure_reports_other_programs_lines_and_errors() {
        let mut log = Log::new();
        for line in CAPTURED.lines() {
            log.line(line);
        }
        let message = log.message();
        let (other, error) = message.split_once('\n').expect("two reports");
        assert_eq!(other, "remote: Enumerating objects: 3, done.");
        assert!(error.starts_with("error: Cannot build"), "{error}");
    }
}
