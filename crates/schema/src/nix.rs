//! The nix values and topics: a store path, the derivation that builds it, a builder's [`Build`]
//! of a derivation, a host's [`Switch`] to the declaration, and the rule that both follow
//! ([`Attempt`]).
//!
//! The declaration lists each system and app as a store path and its derivation
//! ([`Built`](crate::declaration::Built)). The first builder for a derivation's platform realises
//! it and publishes its [`Build`] on `locket.build.v3`; each host fetches its store paths through
//! `locket:nix/cache` ([`narinfo`]) and publishes its [`Switch`] on `locket.switch.v4`. Each event carries the
//! serial of the declaration that specified the work, and the serial identifies the attempt: a
//! build or a switch that has ended is not started again for the same serial.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::{Declaration, Platform};
use crate::kernel::Exit;
use crate::{Event, Name, ParseError, Result, TopicName};

pub mod narinfo;

/// A store path: `/nix/store/<hash part>-<name>`, where the hash part is 32 characters of nix's
/// base-32 alphabet, and the name is characters of `A-Za-z0-9+-._?=` that does not start with a
/// period.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
#[serde(try_from = "String", into = "String")]
pub struct StorePath(String);

/// The directory of every store path.
pub const STORE: &str = "/nix/store";

/// The most store paths given to one `nix-store` command, which keeps each command's arguments
/// within the system's limit.
pub const BATCH: usize = 1024;

/// The characters of nix's base-32 alphabet, in order of value.
pub const BASE32: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

/// The length of a store path's hash part.
const HASH_PART: usize = 32;

impl StorePath {
    /// Returns the hash part: the `<hash part>` of `/nix/store/<hash part>-<name>`, by which a
    /// binary cache names the path's narinfo.
    #[must_use]
    pub fn hash_part(&self) -> &str {
        &self.0[STORE.len() + 1..][..HASH_PART]
    }

    /// Returns the name: the `<name>` of `/nix/store/<hash part>-<name>`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.0[STORE.len() + 1 + HASH_PART + 1..]
    }

    /// Returns the path as a string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for StorePath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<StorePath> for String {
    fn from(path: StorePath) -> String {
        path.0
    }
}

impl TryFrom<String> for StorePath {
    type Error = ParseError;

    /// Parses a store path as [`FromStr`] does, keeping `path`'s allocation.
    fn try_from(path: String) -> Result<StorePath, ParseError> {
        let named = |name: &str| {
            let allowed = |c: char| c.is_ascii_alphanumeric() || "+-._?=".contains(c);
            !name.is_empty() && !name.starts_with('.') && name.chars().all(allowed)
        };
        let valid = (path.strip_prefix(STORE))
            .and_then(|rest| rest.strip_prefix('/'))
            .and_then(|rest| rest.split_at_checked(HASH_PART))
            .is_some_and(|(hash, rest)| {
                hash.bytes().all(|byte| BASE32.contains(&byte))
                    && rest.strip_prefix('-').is_some_and(named)
            });
        if valid {
            Ok(StorePath(path))
        } else {
            Err(ParseError::new("store path", &path))
        }
    }
}

impl FromStr for StorePath {
    type Err = ParseError;

    /// Parses the path of a store object: `/nix/store/`, a hash part of 32 characters of nix's
    /// base-32 alphabet, `-`, and a name.
    fn from_str(s: &str) -> Result<StorePath, ParseError> {
        StorePath::try_from(s.to_owned())
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl proptest::arbitrary::Arbitrary for StorePath {
    type Parameters = ();
    type Strategy = proptest::strategy::BoxedStrategy<StorePath>;

    /// Generates store paths of any hash part and a name of up to 16 characters.
    fn arbitrary_with((): ()) -> Self::Strategy {
        use proptest::strategy::Strategy as _;
        (
            "[0-9a-df-np-sv-z]{32}",
            "[A-Za-z0-9+_?=-][A-Za-z0-9+._?=-]{0,15}",
        )
            .prop_map(|(hash, name)| StorePath(format!("{STORE}/{hash}-{name}")))
            .boxed()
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
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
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
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub enum BuildStage {
    /// The builder is realising the derivation.
    Building,
    /// The build ended: `Ok` if the builder has the output and a GC root for it, otherwise the
    /// reason it failed.
    Done(Result<(), BuildError>),
}

/// The number of lines of a program's standard error that its failure reports ([`tail`]).
pub const LINES: usize = 25;

/// Returns the last [`LINES`] of `lines` that are not blank, in order, one per line: the
/// [`output`](Exited::output) of a program that failed.
pub fn tail<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
    let lines = lines.into_iter().filter(|line| !line.trim().is_empty());
    let lines: Vec<&str> = lines.collect();
    lines[lines.len().saturating_sub(LINES)..].join("\n")
}

/// A program that did not exit with status 0, and the last output it wrote to standard error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
#[error(
    "`{program}` {status}{}",
    if output.is_empty() { String::new() } else { format!(": {output}") }
)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Exited {
    /// The program.
    pub program: String,
    /// How it ended.
    pub status: Exit,
    /// The last lines written to standard error: nix's error messages, and any other lines.
    pub output: String,
}

/// The reason a build failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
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
    /// A request the build sent was rejected, with the handler's report.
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
    const TOPIC: TopicName = TopicName::from_static("locket.build.v3");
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
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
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
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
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
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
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
    /// A request the switch sent was rejected, with the handler's report.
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
    /// No builder holds or builds `path`, which the host needs: the builder has no narinfo of
    /// it.
    #[error("no builder has `{path}`")]
    Uncached {
        /// The store path.
        path: StorePath,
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
    const TOPIC: TopicName = TopicName::from_static("locket.switch.v4");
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
    /// The serial of the declaration that the attempt is for.
    pub serial: u64,
    /// Whether the attempt ended, either successfully or rejected.
    pub ended: bool,
}

include!(concat!(env!("OUT_DIR"), "/nix/cache.rs"));
include!(concat!(env!("OUT_DIR"), "/nix/copy.rs"));

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            StorePath 97b293b607ff250a
            Derivation e70e6298352fed90
            Build 245b156ddbb3d2a9
            BuildStage ebdd51e17a51eb9b
            Switch e70a433ce0194ad1
            Stage 84eb2bdea25934d4
            Narinfo 2a2f8cfedbe48d7c
            Nar 17a4eca78ffdbefd
            Missing 1d26cfb5e7495bcb
            Add 1817984f62863ef1
        "#]]
        .assert_eq(&schemas!(
            StorePath, Derivation, Build, BuildStage, Switch, Stage, Narinfo, Nar, Missing, Add
        ));
    }
}
