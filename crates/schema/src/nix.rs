//! The nix values and topics: a store path, the derivation that builds it, a builder's [`Build`]
//! of a derivation, a host's [`Switch`] to the declaration, and the rule that both follow
//! ([`due`]).
//!
//! The declaration lists each system and app as a store path and its derivation
//! ([`Built`](crate::declaration::Built)). The first builder for a derivation's platform realises
//! it and publishes its [`Build`] on `locket:build@2`; each host fetches its store paths through
//! `locket:nix/store` and publishes its [`Switch`] on `locket:switch@3`. Each event carries the
//! serial of the declaration that specified the work, and the serial identifies the attempt: a
//! build or a switch that has ended is not started again for the same serial.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::{Declaration, Platform};
use crate::{Event, Name, ParseError, Result, TopicName};

/// The interface of a nix store, as a world names it.
pub const STORE: &str = "locket:nix/store@3.0.0";

/// The interface of a nix store that accepts store objects copied to it, as a world names it.
pub const COPY: &str = "locket:nix/copy@3.0.0";

/// A store path: `/nix/store/<digest>-<name>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct StorePath(pub String);

impl StorePath {
    /// Returns the hash part: the `<digest>` of `/nix/store/<digest>-<name>`, or an empty string
    /// for a path outside `/nix/store`.
    pub fn hash_part(&self) -> &str {
        let name = self.0.strip_prefix("/nix/store/").unwrap_or_default();
        name.split_once('-').map_or(name, |(digest, _)| digest)
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for StorePath {
    type Err = ParseError;

    /// Parses the path of a store object: `/nix/store/` followed by a single name.
    fn from_str(s: &str) -> Result<StorePath, ParseError> {
        let named = |name: &str| !name.is_empty() && !name.contains('/');
        if s.strip_prefix("/nix/store/").is_some_and(named) {
            Ok(StorePath(s.into()))
        } else {
            Err(ParseError::new("store path", s))
        }
    }
}

/// A derivation, and the platform it builds on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Derivation {
    /// The store path of the derivation: `/nix/store/<digest>-<name>.drv`.
    pub path: StorePath,
    /// The derivation's `system`: the first builder for this platform realises it.
    pub platform: Platform,
}

/// A builder's build of a derivation, for the declaration with `serial`. Published by `nix`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Build {
    /// The store path of the derivation.
    pub derivation: StorePath,
    /// The serial of the declaration that the build is for.
    pub serial: u64,
    /// The stage of the build.
    pub stage: BuildStage,
}

/// The stage of a build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum BuildStage {
    /// The builder is realising the derivation.
    Building,
    /// The build ended: `Ok` if the builder has the output and a GC root for it, otherwise the
    /// reason it failed.
    Done(Result<(), BuildError>),
}

/// A program that exited with a nonzero status, and the last output it wrote to standard error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
#[error(
    "`{program}` exited with status {status}{}",
    if output.is_empty() { String::new() } else { format!(": {output}") }
)]
pub struct Exited {
    /// The program.
    pub program: String,
    /// The exit status, or 128 plus the signal number if a signal terminated the program.
    pub status: i32,
    /// The last lines written to standard error: nix's error messages, and any other lines.
    pub output: String,
}

/// The reason a build failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
pub enum BuildError {
    /// nix, or a program run by the build, failed.
    #[error(transparent)]
    Exited(Exited),
    /// nix printed output that does not parse.
    #[error("invalid {what}: `{printed}`")]
    Unreadable {
        /// The kind of value expected in the output.
        what: String,
        /// The output.
        printed: String,
    },
    /// A request made by the build was rejected, with the handler's report.
    #[error("{0}")]
    Rejected(String),
}

impl Build {
    /// Returns the build as an attempt at its serial.
    pub fn attempt(&self) -> Attempt {
        Attempt {
            serial: self.serial,
            ended: matches!(self.stage, BuildStage::Done(_)),
        }
    }
}

impl Event for Build {
    const TOPIC: TopicName = TopicName::from_static("locket:build@2");
    type Key = StorePath;

    fn key(&self) -> StorePath {
        self.derivation.clone()
    }

    /// Returns whether `host` builds the derivation `key`, that is, whether it is the first
    /// builder for the platform of a derivation in the declaration ([`Declaration::builds`]).
    fn writes(declaration: &Declaration, host: &Name, key: &StorePath) -> bool {
        (declaration.builds(host)).any(|built| built.derivation.path == *key)
    }
}

/// A host's switch to the declaration with `serial`: the host fetches its store paths, then
/// switches to its system. `nixos` and `nix-darwin` publish it at each stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Switch {
    /// The host.
    pub host: Name,
    /// The serial of the declaration that the host is switching to.
    pub serial: u64,
    /// The system that the host is switching to, or `None` if the declaration does not specify
    /// one and the host runs its image.
    pub system: Option<StorePath>,
    /// The stage of the switch.
    pub stage: Stage,
}

/// The stage of a switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Stage {
    /// The host is fetching its store paths: its system and each app assigned to it, first from
    /// nix's substituters, then from the builder.
    Fetching,
    /// The host is activating the system.
    Switching,
    /// The host is rebooting into the system, because the system changes Linux or a filesystem.
    Rebooting {
        /// The boot that the host is rebooting from: Linux's `/proc/sys/kernel/random/boot_id`.
        boot_id: String,
    },
    /// The host is waiting for the switch to be confirmed, and reverts it if it is not.
    Confirming,
    /// The switch ended: `Ok` if the host runs the declaration, otherwise the reason it does not.
    Done(Result<(), SwitchError>),
}

/// The reason a switch ended without the host running the new system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
pub enum SwitchError {
    /// A program run by the switch failed.
    #[error(transparent)]
    Exited(Exited),
    /// A program printed output that does not parse.
    #[error("invalid {what}: `{printed}`")]
    Unreadable {
        /// The kind of value expected in the output.
        what: String,
        /// The output.
        printed: String,
    },
    /// A request made by the switch was rejected, with the handler's report.
    #[error("{0}")]
    Rejected(String),
    /// The activation of the system failed, and the previous system was restored. Contains
    /// the result reported by systemd or launchd.
    #[error("activation failed: {result}")]
    Activation {
        /// The result the service manager reported.
        result: String,
    },
    /// The switch was not confirmed within the confirm timeout, and was reverted.
    #[error("switch not confirmed before the timeout; reverted")]
    Unconfirmed,
    /// The host runs `current` instead of the new system: its boot fell back, or it activated
    /// the system but runs another.
    #[error("host is running `{current}` instead")]
    Runs {
        /// The system that the host runs.
        current: StorePath,
    },
    /// The revert failed, so the host may run neither system. Contains systemd's result.
    #[error("revert failed: {result}")]
    Revert {
        /// The result the service manager reported.
        result: String,
    },
}

impl Switch {
    /// Returns the switch as an attempt at its serial.
    pub fn attempt(&self) -> Attempt {
        Attempt {
            serial: self.serial,
            ended: matches!(self.stage, Stage::Done(_)),
        }
    }
}

impl Event for Switch {
    const TOPIC: TopicName = TopicName::from_static("locket:switch@3");
    type Key = Name;

    fn key(&self) -> Name {
        self.host.clone()
    }

    /// Returns whether `host` is the host named by `key`: a host may only write its own switch.
    fn writes(_: &Declaration, host: &Name, key: &Name) -> bool {
        host == key
    }
}

/// The last attempt at work specified by a declaration: its serial, and whether it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    /// The serial of the declaration that the attempt was made for.
    pub serial: u64,
    /// Whether the attempt ended, either successfully or rejected.
    pub ended: bool,
}

/// The next step for work specified by a declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Start a new attempt at the declaration's serial.
    Begin,
    /// Resume the attempt at the declaration's serial, which has not ended.
    Resume,
    /// Nothing: the attempt at the declaration's serial ended, either successfully or rejected.
    Done,
}

/// Returns the next step for work specified by the declaration with `serial`, given the last
/// attempt.
///
/// If there is no attempt or the attempt is for an older serial, a new attempt begins. An attempt
/// at this serial that has not ended is resumed. An attempt at this serial that has ended is final
/// until a declaration with a newer serial. A transient failure within an attempt is retried and
/// never ends the attempt.
///
/// # Examples
///
/// ```
/// use schema::nix::{Attempt, Due, due};
///
/// assert_eq!(due(2, None), Due::Begin);
/// assert_eq!(due(2, Some(Attempt { serial: 1, ended: true })), Due::Begin);
/// assert_eq!(due(2, Some(Attempt { serial: 2, ended: false })), Due::Resume);
/// assert_eq!(due(2, Some(Attempt { serial: 2, ended: true })), Due::Done);
/// ```
pub fn due(serial: u64, attempt: Option<Attempt>) -> Due {
    match attempt {
        Some(attempt) if attempt.serial >= serial && attempt.ended => Due::Done,
        Some(attempt) if attempt.serial >= serial => Due::Resume,
        Some(_) | None => Due::Begin,
    }
}

include!(concat!(env!("OUT_DIR"), "/nix.rs"));

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn due_begins_resumes_or_stands_by_serial() {
        let attempt = |serial, ended| Some(Attempt { serial, ended });
        let attempts = [None, attempt(1, true), attempt(2, false), attempt(2, true)];
        let expected = [Due::Begin, Due::Begin, Due::Resume, Due::Done];
        assert_eq!(attempts.map(|attempt| due(2, attempt)), expected);
    }

    #[test]
    fn schemas() {
        expect![[r#"
            StorePath 97b293b607ff250a
            Derivation 607eac3b48d015f2
            Build 5caa8216892eaa58
            BuildStage ab59269ee5053edb
            Switch 82539f3ff4f63fea
            Stage 8f687e5d00b86e8b
            Requisites 284fee721931db8f
            Missing 1d26cfb5e7495bcb
            Export 284fee721931db8f
            Import ae7e02864c3264af
        "#]]
        .assert_eq(&schemas!(
            StorePath, Derivation, Build, BuildStage, Switch, Stage, Requisites, Missing, Export,
            Import
        ));
    }
}
