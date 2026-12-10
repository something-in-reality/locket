//! nix's standard error under `--log-format internal-json`, read a line at a time: what a build
//! reports as it runs, and what a failure reports.
//!
//! nix writes each event as `@nix ` and a JSON object: an activity starts and stops, a result is
//! reported of an activity, and a message is written at a verbosity level. Any other line is
//! another program's.

use std::collections::{HashMap, VecDeque};

use serde::Deserialize;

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

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    /// A failing `nix build` of a one-line derivation under `--log-format internal-json`, as nix
    /// 2.34.8 wrote it, its repeated progress results thinned, with a line of another program and
    /// an action of no event inserted before the error.
    const CAPTURED: &str = include_str!("build.log");

    #[test]
    fn a_build_reports_its_builds_progress_and_its_log_lines() {
        let mut log = Log::default();
        let reported: Vec<Building> = CAPTURED.lines().filter_map(|line| log.read(line)).collect();
        let progress = |done, expected, running, failed| {
            Building::Progress(Builds {
                done,
                expected,
                running,
                failed,
            })
        };
        assert_eq!(
            reported,
            [
                progress(0, 0, 0, 0),
                progress(0, 1, 0, 0),
                progress(0, 1, 1, 0),
                Building::Line("building 1790850874597165000".into()),
                progress(0, 1, 0, 1),
            ]
        );
    }

    #[test]
    fn a_failure_reports_other_programs_lines_and_nix_s_errors() {
        let mut log = Log::default();
        for line in CAPTURED.lines() {
            log.read(line);
        }
        expect![[r#"
            remote: Enumerating objects: 3, done.
            error: Cannot build '/nix/store/7ivs6pay5p8878wmv7m9y1qxlap9jxxx-locket-capture.drv'.
                   Reason: builder failed with exit code 1.
                   Output paths:
                     /nix/store/hsl911bqqlwgw4y9b8wlaqhd2rq12srw-locket-capture
                   Last 1 log lines:
                   > building 1790850874597165000
                   For full logs, run:
                     nix log /nix/store/7ivs6pay5p8878wmv7m9y1qxlap9jxxx-locket-capture.drv"#]]
        .assert_eq(&log.cause());
    }

    #[test]
    fn a_failure_reports_the_last_lines_of_a_program_that_is_not_nix() {
        let mut log = Log::default();
        for line in 0..LINES + 5 {
            assert_eq!(log.read(&format!("line {line}")), None);
        }
        let cause = log.cause();
        let lines: Vec<&str> = cause.lines().collect();
        assert_eq!(lines.len(), LINES);
        assert_eq!(lines.first(), Some(&"line 5"));
        assert_eq!(lines.last(), Some(&"line 29"));
    }
}
