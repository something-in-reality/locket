//! nix's values and topics: a store path, the derivation that makes it, a builder's [`Build`] of a
//! derivation, a host's [`Switch`] to the declaration, and the rule both follow ([`due`]).
//!
//! The declaration names each system and app as a store path and its derivation
//! ([`Built`](crate::declaration::Built)). The first builder of a derivation's platform realises
//! it and publishes its [`Build`] on `locket:build@1`; each host fetches what it holds through
//! `locket:nix/store` and publishes its [`Switch`] on `locket:switch@2`. Each is of the serial of
//! the declaration that stated it, and the serial is the attempt: a build or a switch that ended
//! is not begun again for its serial.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::Platform;
use crate::native::Request;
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
    Done(Result<(), String>),
}

impl Build {
    /// Returns it as an attempt of its serial.
    pub fn attempt(&self) -> Attempt<'_> {
        Attempt {
            serial: self.serial,
            ended: match &self.stage {
                BuildStage::Building => None,
                BuildStage::Done(outcome) => Some(ended(outcome)),
            },
        }
    }
}

impl Event for Build {
    const TOPIC: TopicName = TopicName::from_static("locket:build@1");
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
    /// The switch ended: `Ok` where the host runs the declaration, or why it runs the one before.
    Done(Result<(), String>),
}

impl Switch {
    /// Returns it as an attempt of its serial.
    pub fn attempt(&self) -> Attempt<'_> {
        Attempt {
            serial: self.serial,
            ended: match &self.stage {
                Stage::Done(outcome) => Some(ended(outcome)),
                Stage::Fetching
                | Stage::Switching
                | Stage::Rebooting { .. }
                | Stage::Confirming => None,
            },
        }
    }
}

impl Event for Switch {
    const TOPIC: TopicName = TopicName::from_static("locket:switch@2");
    type Key = Name;

    fn key(&self) -> Name {
        self.host.clone()
    }
}

/// Returns how an attempt that ended `outcome` ended.
fn ended(outcome: &Result<(), String>) -> Result<(), &str> {
    match outcome {
        Ok(()) => Ok(()),
        Err(why) => Err(why),
    }
}

/// The last attempt at work a declaration states: its serial, and how it ended, where it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt<'a> {
    /// The serial of the declaration it was made for.
    pub serial: u64,
    /// How it ended: `Ok`, or why it was rejected; `None` while it runs.
    pub ended: Option<Result<(), &'a str>>,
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
/// assert_eq!(due(2, Some(Attempt { serial: 1, ended: Some(Err("failed")) })), Due::Begin);
/// assert_eq!(due(2, Some(Attempt { serial: 2, ended: None })), Due::Resume);
/// assert_eq!(due(2, Some(Attempt { serial: 2, ended: Some(Err("failed")) })), Due::Done);
/// ```
pub fn due(serial: u64, attempt: Option<Attempt<'_>>) -> Due {
    match attempt {
        Some(attempt) if attempt.serial >= serial => match attempt.ended {
            None => Due::Resume,
            Some(_) => Due::Done,
        },
        Some(_) | None => Due::Begin,
    }
}

/// `requisites` of `locket:nix/store`: the closure of `paths`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Requisites {
    /// The paths.
    pub paths: Vec<StorePath>,
}

impl Request for Requisites {
    const INTERFACE: &'static str = STORE;
    const FUNCTION: &'static str = "requisites";
    type Response = Vec<StorePath>;
}

/// `missing` of `locket:nix/store`: those of `paths` the store does not hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Missing {
    /// The paths.
    pub paths: Vec<StorePath>,
}

impl Request for Missing {
    const INTERFACE: &'static str = STORE;
    const FUNCTION: &'static str = "missing";
    type Response = Vec<StorePath>;
}

/// `export` of `locket:nix/store`: `paths`, each after its references, as the response's stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Export {
    /// The paths.
    pub paths: Vec<StorePath>,
}

impl Request for Export {
    const INTERFACE: &'static str = STORE;
    const FUNCTION: &'static str = "export";
    type Response = ();
}

/// `import` of `locket:nix/store`: adds the store objects of the request's stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Import;

impl Request for Import {
    const INTERFACE: &'static str = STORE;
    const FUNCTION: &'static str = "import";
    type Response = ();
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_store_path_is_written_and_parsed() {
        let path = "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-hello-2.12.drv";
        assert_eq!(
            path.parse::<StorePath>().map(|path| path.to_string()),
            Ok(path.into())
        );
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
        assert_eq!(due(3, attempt(2, None)), Due::Begin);
        assert_eq!(due(3, attempt(2, Some(Ok(())))), Due::Begin);
        assert_eq!(due(3, attempt(3, None)), Due::Resume);
        assert_eq!(due(3, attempt(3, Some(Ok(())))), Due::Done);
        assert_eq!(due(3, attempt(3, Some(Err("failed")))), Due::Done);
        assert_eq!(due(3, attempt(4, None)), Due::Resume);
    }

    #[test]
    fn a_build_and_a_switch_are_attempts_of_their_serial() {
        let build = |stage| Build {
            derivation: StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-a.drv".into()),
            serial: 2,
            stage,
        };
        assert_eq!(build(BuildStage::Building).attempt().ended, None);
        let failed = build(BuildStage::Done(Err("exit 1".into())));
        assert_eq!(failed.attempt().ended, Some(Err("exit 1")));
        let switch = |stage| Switch {
            host: Name::from_static("york"),
            serial: 2,
            system: None,
            stage,
        };
        assert_eq!(switch(Stage::Confirming).attempt().ended, None);
        assert_eq!(switch(Stage::Done(Ok(()))).attempt().ended, Some(Ok(())));
    }

    #[test]
    fn schemas() {
        expect![[r#"
            StorePath 97b293b607ff250a
            Derivation 607eac3b48d015f2
            Build 3d193b411014a5dc
            BuildStage 72712784897e9736
            Switch 840b53ee48e11872
            Stage e50d357b80458eb8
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
