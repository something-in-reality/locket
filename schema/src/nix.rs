//! nix's values and topics: a store path, the derivation that makes it, a builder's [`Build`] of a
//! derivation, a host's [`Switch`] to the declaration, and the rule both follow ([`due`]).
//!
//! The declaration names each system and app as a store path and its derivation
//! ([`Built`](crate::declaration::Built)). The first builder of a derivation's platform realises
//! it and publishes its [`Build`] on `locket:build@2`; each host fetches what it holds through
//! `locket:nix/store` and publishes its [`Switch`] on `locket:switch@3`. Each is of the serial of
//! the declaration that stated it, and the serial is the attempt: a build or a switch that ended
//! is not begun again for its serial.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::Platform;
use crate::{Error, Event, Name, Result, TopicName};

/// The interface of a nix store, as a world names it.
pub const STORE: &str = "locket:nix/store@1.0.0";

/// A store path: `/nix/store/<digest>-<name>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct StorePath(pub String);

impl StorePath {
    /// Returns its hash part: the `<digest>` of `/nix/store/<digest>-<name>`; empty for a path
    /// that is not of `/nix/store`.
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
    type Err = Error;

    /// Parses a path of a store object: `/nix/store/` and one name.
    fn from_str(s: &str) -> Result<StorePath> {
        let named = |name: &str| !name.is_empty() && !name.contains('/');
        if s.strip_prefix("/nix/store/").is_some_and(named) {
            Ok(StorePath(s.into()))
        } else {
            Err(Error::Reject(format!("invalid store path `{s}`")))
        }
    }
}

/// A derivation, and the platform it builds on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Derivation {
    /// Its store path: `/nix/store/<digest>-<name>.drv`.
    pub path: StorePath,
    /// Its `system`: the first builder of this platform realises it.
    pub platform: Platform,
}

/// A builder's build of a derivation, for the declaration of `serial`. `nix` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Build {
    /// The derivation's store path.
    pub derivation: StorePath,
    /// The serial of the declaration it is built for.
    pub serial: u64,
    /// How far it is.
    pub stage: BuildStage,
}

/// How far a build is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum BuildStage {
    /// The builder realises the derivation.
    Building,
    /// The build ended: `Ok` where the builder holds the output, rooted, or why it failed.
    Done(Result<(), BuildError>),
}

/// A program that exited with a status other than 0, and what it wrote last to standard error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
#[error(
    "`{program}` exited with status {status}{}",
    if output.is_empty() { String::new() } else { format!(": {output}") }
)]
pub struct Exited {
    /// The program.
    pub program: String,
    /// Its exit status: 128 and the signal's number where a signal ended it.
    pub status: i32,
    /// The last lines it wrote to standard error: nix's error messages, and any other line.
    pub output: String,
}

/// Why a build failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
pub enum BuildError {
    /// nix, or a program the build ran, failed.
    #[error(transparent)]
    Exited(Exited),
    /// nix printed what does not parse.
    #[error("invalid {what}: `{printed}`")]
    Unreadable {
        /// What it should have printed.
        what: String,
        /// What it printed.
        printed: String,
    },
    /// A request of the build was refused: the handler's report.
    #[error("{0}")]
    Rejected(String),
}

impl Build {
    /// Returns it as an attempt of its serial.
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
}

/// A host's switch to the declaration of `serial`: what it holds fetched, then its system
/// switched to. `nixos` and `nix-darwin` publish it at each stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Switch {
    /// The host.
    pub host: Name,
    /// The serial of the declaration it switches to.
    pub serial: u64,
    /// The system it switches to; `None` where the declaration states none, and the host runs
    /// its image.
    pub system: Option<StorePath>,
    /// How far it is.
    pub stage: Stage,
}

/// How far a switch is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Stage {
    /// The host fetches what it holds: its system and each app placed on it, first from nix's
    /// substituters, then from the builder.
    Fetching,
    /// The host activates the system.
    Switching,
    /// The host reboots into the system, which changes Linux or a filesystem.
    Rebooting {
        /// The boot the host reboots from: Linux's `/proc/sys/kernel/random/boot_id`.
        boot_id: String,
    },
    /// The host waits for the switch to be confirmed, and reverts it where it is not.
    Confirming,
    /// The switch ended: `Ok` where the host runs the declaration, or why it does not.
    Done(Result<(), SwitchError>),
}

/// Why a switch ended without the host running the system switched to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
pub enum SwitchError {
    /// A program of the switch failed.
    #[error(transparent)]
    Exited(Exited),
    /// A program printed what does not parse.
    #[error("invalid {what}: `{printed}`")]
    Unreadable {
        /// What it should have printed.
        what: String,
        /// What it printed.
        printed: String,
    },
    /// A request of the switch was refused: the handler's report.
    #[error("{0}")]
    Rejected(String),
    /// The system's activation failed, and the system before was restored: systemd's or
    /// launchd's result.
    #[error("activation failed: {result}")]
    Activation {
        /// The result the service manager reported.
        result: String,
    },
    /// The switch was not confirmed within the confirm timeout, and was reverted.
    #[error("not confirmed within the confirm timeout; reverted")]
    Unconfirmed,
    /// The host runs `current`, not the system switched to: its boot fell back, or it activated
    /// and runs another.
    #[error("the host runs `{current}`")]
    Runs {
        /// The system the host runs.
        current: StorePath,
    },
    /// The revert failed, so the host may run neither system: systemd's result.
    #[error("revert failed: {result}")]
    Revert {
        /// The result the service manager reported.
        result: String,
    },
}

impl Switch {
    /// Returns it as an attempt of its serial.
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
}

/// The last attempt at work a declaration states: its serial, and whether it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    /// The serial of the declaration it was made for.
    pub serial: u64,
    /// Whether it ended, held or rejected.
    pub ended: bool,
}

/// What is due for work a declaration states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// A new attempt, of the declaration's serial.
    Begin,
    /// The attempt of the declaration's serial, which has not ended.
    Resume,
    /// Nothing: the attempt of the declaration's serial ended, whether it held or was rejected.
    Done,
}

/// Returns what is due for work the declaration of `serial` states, given its last attempt.
///
/// An attempt of an older serial, or none, is followed by a new one; one of this serial not
/// ended is resumed; one of this serial ended stands, until a declaration of a newer serial. A
/// transient failure inside an attempt is retried, and never ends it.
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
    fn a_store_path_is_written_and_parsed() {
        let path = "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-hello-2.12.drv";
        let parsed = path.parse::<StorePath>();
        assert_eq!(parsed, Ok(StorePath(path.into())));
        for invalid in ["hello", "/nix/store/", "/nix/store/a/b"] {
            assert!(invalid.parse::<StorePath>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn a_store_path_s_hash_part_is_the_digest_before_its_name() {
        let path = StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-hello-2.12.drv".into());
        assert_eq!(path.hash_part(), "0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx");
        assert_eq!(StorePath("hello".into()).hash_part(), "");
    }

    // Work of an older serial, or none, begins anew; of this serial it resumes until it ends,
    // and then stands, held or rejected.
    #[test]
    fn work_is_due_once_per_serial() {
        let attempt = |serial, ended| Some(Attempt { serial, ended });
        assert_eq!(due(3, None), Due::Begin);
        assert_eq!(due(3, attempt(2, false)), Due::Begin);
        assert_eq!(due(3, attempt(2, true)), Due::Begin);
        assert_eq!(due(3, attempt(3, false)), Due::Resume);
        assert_eq!(due(3, attempt(3, true)), Due::Done);
        assert_eq!(due(3, attempt(4, false)), Due::Resume);
    }

    #[test]
    fn a_build_and_a_switch_are_attempts_of_their_serial() {
        let build = |stage| Build {
            derivation: crate::test::path("a.drv"),
            serial: 2,
            stage,
        };
        assert!(!build(BuildStage::Building).attempt().ended);
        let failed = build(BuildStage::Done(Err(BuildError::Exited(Exited {
            program: "nix".into(),
            status: 1,
            output: String::new(),
        }))));
        assert!(failed.attempt().ended);
        let switch = |stage| Switch {
            host: crate::test::GUEST,
            serial: 2,
            system: None,
            stage,
        };
        assert!(!switch(Stage::Confirming).attempt().ended);
        assert!(
            switch(Stage::Done(Err(SwitchError::Unconfirmed)))
                .attempt()
                .ended
        );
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
            Requisites 1d26cfb5e7495bcb
            Missing 1d26cfb5e7495bcb
            Export 1d26cfb5e7495bcb
            Import ae7e02864c3264af
        "#]]
        .assert_eq(&schemas!(
            StorePath, Derivation, Build, BuildStage, Switch, Stage, Requisites, Missing, Export,
            Import
        ));
    }
}
