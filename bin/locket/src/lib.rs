//! The `locket` command: the operator, with a person in front of it.
//!
//! The command is run by the operator, on any machine ([`Machine`]). It reads the key, the
//! locket's files as nix reads them (`files`) and the release it is installed with
//! ([`Release`]), and runs a kernel of its own in its process: the operator's kernel
//! ([`Operator`]), which is no host and is in no declaration, whose endpoint's key is the
//! locket's, which every host admits.
//!
//! [`deploy()`] states the declaration once, shows the `Plan`, and on consent takes the steps
//! `step` decides of it: applies it, signs the declaration and hands it to the hosts, copies each
//! builder the derivations it lacks, publishes it, and follows every host to it (`watch`). [`status`] and [`logs`] read the
//! log, each first handing the newest declaration to a host that missed it. [`ssh()`] opens a
//! shell on a host, [`cost()`] asks each account's provider what it cost, and [`seal()`] seals a
//! secret at its path in the locket's directory.

use std::fmt;
use std::process::ExitCode;

use anstyle::{AnsiColor, Style};
use schema::Name;

mod cost;
mod darwin;
mod deploy;
mod files;
mod key;
mod new;
mod nix;
mod operator;
mod plan;
mod release;
mod ssh;
mod step;
mod update;
mod watch;

pub use crate::cost::cost;
pub use crate::deploy::{Consent, Refusal, deploy, given};
pub use crate::files::{moved, seal};
pub use crate::key::{credential, export as export_key, import as import_key, read as read_key};
pub use crate::new::{New, app as new_app, decide as new_decide, locket as new_locket};
pub use crate::operator::{Address, Kernels, Machine, Opened, Operator, Running, Within};
pub use crate::release::{Release, WASM, world};
pub use crate::ssh::{connect, ssh};
pub use crate::update::run as update;
pub use crate::watch::{Moment, QUIET, Query, Shown, logs, status};

/// A host as a command names it: `[LOCKET/]HOST`, its locket named where the directory is a
/// chain whose lockets state hosts of that name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRef {
    /// The locket; the one locket the directory states where `None`.
    pub locket: Option<Name>,
    /// The host.
    pub host: Name,
}

impl std::str::FromStr for HostRef {
    type Err = identity::Error;

    /// Parses `[LOCKET/]HOST`.
    fn from_str(text: &str) -> Result<HostRef, identity::Error> {
        Ok(match text.split_once('/') {
            Some((locket, host)) => HostRef {
                locket: Some(locket.parse()?),
                host: host.parse()?,
            },
            None => HostRef {
                locket: None,
                host: text.parse()?,
            },
        })
    }
}

impl fmt::Display for HostRef {
    /// Writes `[LOCKET/]HOST`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.locket {
            Some(locket) => write!(f, "{locket}/{}", self.host),
            None => write!(f, "{}", self.host),
        }
    }
}

/// How a command ends, as its exit code states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Every host runs the declaration; nothing failed.
    Converged,
    /// A refusal, a build, a switch or a change failed.
    Failed,
    /// The command line was refused.
    Usage,
    /// Hosts are still on their way.
    Unfinished,
    /// An interrupt ended the command; the hosts continue.
    Interrupted,
}

impl From<Exit> for u8 {
    fn from(exit: Exit) -> u8 {
        match exit {
            Exit::Converged => 0,
            Exit::Failed => 1,
            Exit::Usage => 2,
            Exit::Unfinished => 75,
            Exit::Interrupted => 130,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> ExitCode {
        ExitCode::from(u8::from(exit))
    }
}

/// What a line says of its subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// `+`, green: new.
    New,
    /// `~`, yellow: changed.
    Change,
    /// `±`, yellow: replaced.
    Replace,
    /// `-`, red: removed.
    Remove,
    /// `=`, dimmed: unchanged.
    Same,
    /// `✓`, green: done.
    Done,
    /// `…`, dimmed: in progress.
    Working,
    /// `✗`, red: failed.
    Failed,
    /// `○`, dimmed: does not answer.
    Silent,
    /// `!`, yellow: a note, which changes nothing.
    Note,
}

impl Mark {
    /// Returns the mark's symbol and style.
    fn glyph(self) -> (char, Style) {
        let (green, yellow, red) = (AnsiColor::Green, AnsiColor::Yellow, AnsiColor::Red);
        match self {
            Mark::New => ('+', green.on_default()),
            Mark::Change => ('~', yellow.on_default()),
            Mark::Replace => ('±', yellow.on_default()),
            Mark::Remove => ('-', red.on_default()),
            Mark::Same => ('=', Style::new().dimmed()),
            Mark::Done => ('✓', green.on_default()),
            Mark::Working => ('…', Style::new().dimmed()),
            Mark::Failed => ('✗', red.on_default()),
            Mark::Silent => ('○', Style::new().dimmed()),
            Mark::Note => ('!', yellow.on_default()),
        }
    }
}

/// A line a command writes: a [`Mark`], one symbol in its colour, and its text. `anstream`
/// writes the colour, and strips it where the stream is no terminal or `NO_COLOR` is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// What the line says of its subject.
    pub mark: Mark,
    /// The subject and what is said of it.
    pub text: String,
}

impl Line {
    /// Returns the line of `mark` and `text`.
    pub fn new(mark: Mark, text: impl Into<String>) -> Line {
        Line {
            mark,
            text: text.into(),
        }
    }
}

impl fmt::Display for Line {
    /// Writes the mark in its style, a space and the text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (glyph, style) = self.mark.glyph();
        write!(f, "{style}{glyph}{style:#} {}", self.text)
    }
}

/// Returns `<count> <noun>`, the noun agreeing in number.
#[must_use]
pub fn counted(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ => format!("{count} {noun}s"),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::test::{CLOUD, LOCKET};

    use super::{Exit, HostRef};

    #[test]
    fn exit_codes_are_0_1_2_75_130() {
        let exits = [
            Exit::Converged,
            Exit::Failed,
            Exit::Usage,
            Exit::Unfinished,
            Exit::Interrupted,
        ];
        assert_eq!(exits.map(u8::from), [0, 1, 2, 75, 130]);
    }

    #[test]
    fn a_host_ref_is_an_optional_locket_and_a_host() {
        let named = HostRef {
            locket: Some(LOCKET),
            host: CLOUD,
        };
        let alone = HostRef {
            locket: None,
            host: CLOUD,
        };
        assert_eq!("test/cloud".parse::<HostRef>().ok(), Some(named));
        assert_eq!("cloud".parse::<HostRef>().ok(), Some(alone));
        assert_matches!(
            "Test/cloud".parse::<HostRef>(),
            Err(identity::Error::Value { .. })
        );
    }
}
