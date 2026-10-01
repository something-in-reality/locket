//! nix's structured log, `--log-format internal-json`, mapped onto `tracing`.
//!
//! nix writes one [`Event`] per standard error line, `@nix ` and a JSON object. An activity is a
//! span under its parent activity, or under the span the command runs in; a result is an event in
//! its activity's span; a message is an event at its own level; any other line is an event
//! carrying the line.
//!
//! A message carrying `raw_msg` is an error report, and one at level 0 is an error. nix prints
//! other output at level 0 too, as a dry run's plan, which is information.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::str::FromStr;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, BufReader};
use tracing::{Span, debug, info, trace};

use crate::error::{Error, Result};

/// The prefix of every event line.
const PREFIX: &str = "@nix ";

/// The result types whose one field is a line a builder wrote.
const BUILD_LOG_LINE: u64 = 101;
const POST_BUILD_LOG_LINE: u64 = 107;

/// One event of nix's structured log.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub(crate) enum Event {
    /// An activity began, under `parent`, or at the root when `parent` is 0.
    Start {
        id: u64,
        #[serde(default)]
        parent: u64,
        level: u8,
        #[serde(rename = "type")]
        kind: u64,
        text: String,
    },
    /// An activity ended.
    Stop { id: u64 },
    /// An activity reported a result.
    Result {
        id: u64,
        #[serde(rename = "type")]
        kind: u64,
        #[serde(default)]
        fields: Vec<Field>,
    },
    /// A message at a verbosity level, with the report's own text when it reports an error.
    Msg {
        level: u8,
        msg: String,
        raw_msg: Option<String>,
    },
    /// An action this crate does not name.
    #[serde(other)]
    Unknown,
}

/// A field of a result: nix writes integers and strings.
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

/// Returns nix's name for an activity type.
fn activity(kind: u64) -> &'static str {
    match kind {
        100 => "copy-path",
        101 => "file-transfer",
        102 => "realise",
        103 => "copy-paths",
        104 => "builds",
        105 => "build",
        106 => "optimise-store",
        107 => "verify-paths",
        108 => "substitute",
        109 => "query-path-info",
        110 => "post-build-hook",
        111 => "build-waiting",
        112 => "fetch-tree",
        _ => "unknown",
    }
}

/// Returns nix's name for a result type.
fn result(kind: u64) -> &'static str {
    match kind {
        100 => "file-linked",
        101 => "build-log-line",
        102 => "untrusted-path",
        103 => "corrupted-path",
        104 => "set-phase",
        105 => "progress",
        106 => "set-expected",
        107 => "post-build-log-line",
        108 => "fetch-status",
        _ => "unknown",
    }
}

/// Emits an event at nix's verbosity `level`: 0 error, 1 warning, 2 and 3 information, 4 and 5
/// debugging, above that tracing.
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

/// Returns a span at nix's verbosity `level`: up to 3 information, 4 and 5 debugging, above that
/// tracing.
macro_rules! span_at {
    ($level:expr, $($argument:tt)+) => {
        match $level {
            0..=3 => tracing::info_span!($($argument)+),
            4 | 5 => tracing::debug_span!($($argument)+),
            _ => tracing::trace_span!($($argument)+),
        }
    };
}

/// One command's log, followed onto `tracing`.
#[derive(Debug)]
pub(crate) struct Log {
    /// The span the command runs in, which holds the activities nix starts at its root.
    root: Span,
    /// The span of each activity started and not yet stopped.
    activities: HashMap<u64, Span>,
    /// The error messages nix wrote, without their styling.
    errors: Vec<String>,
}

impl Log {
    /// Returns a log whose root activities sit under the current span.
    pub(crate) fn new() -> Self {
        Log {
            root: Span::current(),
            activities: HashMap::new(),
            errors: Vec::new(),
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

    /// Returns the error messages nix wrote, one per line.
    pub(crate) fn errors(&self) -> String {
        self.errors.join("\n")
    }

    /// Maps one line onto `tracing`.
    fn line(&mut self, line: &str) {
        let Ok(event) = line.parse::<Event>() else {
            info!(parent: &self.root, "{line}");
            return;
        };
        match event {
            Event::Start {
                id,
                parent,
                level,
                kind,
                text,
            } => {
                let parent = self.activities.get(&parent).unwrap_or(&self.root);
                let span = span_at!(level, parent: parent, "nix", activity = activity(kind), text);
                self.activities.insert(id, span);
            }
            Event::Stop { id } => {
                self.activities.remove(&id);
            }
            Event::Result { id, kind, fields } => {
                let span = self.activities.get(&id).unwrap_or(&self.root);
                if let (BUILD_LOG_LINE | POST_BUILD_LOG_LINE, [Field::Text(line)]) =
                    (kind, fields.as_slice())
                {
                    debug!(parent: span, "{line}");
                } else {
                    trace!(parent: span, result = result(kind), ?fields);
                }
            }
            Event::Msg {
                level,
                msg,
                raw_msg,
            } => {
                let text = anstream::adapter::strip_str(&msg).to_string();
                match (level, raw_msg) {
                    (0, Some(_)) => {
                        tracing::error!(parent: &self.root, "{text}");
                        self.errors.push(text);
                    }
                    (0, None) => info!(parent: &self.root, "{text}"),
                    _ => event_at!(level, parent: &self.root, "{text}"),
                }
            }
            Event::Unknown => trace!(parent: &self.root, "{line}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failing `nix build` of a one-line derivation under `--log-format internal-json`, as Nix
    /// 2.34.8 wrote it, with its repeated progress results thinned, and with a line from another
    /// program and an action this crate does not name inserted before the error.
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
            kind: 105,
            text:
                "building '/nix/store/7ivs6pay5p8878wmv7m9y1qxlap9jxxx-belmont-capture.drv'".into(),
        })));
        assert!(events.contains(&Some(Event::Result {
            id: BUILD,
            kind: BUILD_LOG_LINE,
            fields: vec![Field::Text("building 1790850874597165000".into())],
        })));
        let Some(Some(Event::Msg {
            level: 0,
            msg,
            raw_msg: Some(_),
        })) = events.last()
        else {
            panic!("expected the error last, found {:?}", events.last());
        };
        let message = anstream::adapter::strip_str(msg).to_string();
        assert!(
            message.starts_with(
                "error: Cannot build '/nix/store/7ivs6pay5p8878wmv7m9y1qxlap9jxxx-belmont-capture.drv'.\n       Reason: builder failed with exit code 1."
            ),
            "{message}"
        );
    }
}
