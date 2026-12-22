//! The nix values and topics: a store path, the derivation that builds it, the outcome of a
//! [`Build`], the [`PublicKey`] that verifies what the builder built, and a host's [`Switch`] to
//! the declaration.
//!
//! The declaration names each system and app as a store path and its derivation
//! ([`Built`](crate::declaration::Built)). The builder realises each of its platform, a host of
//! another platform its own system, and each publishes the [`Build`] on `locket.build.v1`. A host
//! copies its other store paths from the builder with nix, and publishes its [`Switch`] on
//! `locket.switch.v1`. Each event carries the serial of the declaration
//! that specified the work: a build that failed, or a switch that has ended, is not started again
//! for the same serial.

use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::declaration::Platform;
use crate::kernel::Exit;
use crate::{Event, Name, ParseError, Result, TopicName};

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
    /// Returns the hash part: the `<hash part>` of `/nix/store/<hash part>-<name>`.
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
    /// The derivation's `system`.
    pub platform: Platform,
}

/// The name for which the builder derives the ed25519 key that signs what it builds.
pub const SIGNER: &str = "builds";

/// The public key of the builder, written `<name>:<key>` with the key's 32 bytes in base64, as nix's
/// `trusted-public-keys` lists it. The builder signs each path it builds with the secret half
/// ([`PublicKey::secret`]), and each host copies only what it signed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PublicKey {
    /// The key's name, which each signature by the key names.
    pub name: String,
    /// The ed25519 public key.
    pub key: [u8; 32],
}

impl PublicKey {
    /// Returns the public key, named `name`, of the ed25519 key whose secret is `secret`.
    #[must_use]
    pub fn of(name: String, secret: &[u8; 32]) -> PublicKey {
        let key = SigningKey::from_bytes(secret).verifying_key().to_bytes();
        PublicKey { name, key }
    }

    /// Returns the key's secret half, whose 32 bytes are `secret`, as `nix store sign` reads it
    /// from its `--key-file`: the name, `:`, and the secret then the public key in base64.
    #[must_use]
    pub fn secret(&self, secret: &[u8; 32]) -> Zeroizing<String> {
        let pair = Zeroizing::new([*secret, self.key].concat());
        let encoded = Zeroizing::new(STANDARD.encode(&*pair));
        Zeroizing::new(format!("{}:{}", self.name, *encoded))
    }
}

impl fmt::Display for PublicKey {
    /// Writes `<name>:<key>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.name, STANDARD.encode(self.key))
    }
}

/// The outcome of a build that the declaration with `serial` names. Published by the host that
/// built it, whose store has the output: `builder` on the builder, and `nixos` or `nix-darwin` on a
/// host that builds its own system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Build {
    /// The store path of the derivation.
    pub derivation: StorePath,
    /// The serial of the declaration.
    pub serial: u64,
    /// `Ok` once the output is in the store of the event's author. The builder has then signed it for
    /// each host to copy, and keeps it. Otherwise the reason the build failed.
    pub outcome: Result<(), BuildError>,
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

impl Event for Build {
    const TOPIC: TopicName = TopicName::from_static("locket.build.v1");
    type Key = StorePath;

    fn key(&self) -> StorePath {
        self.derivation.clone()
    }
}

/// A host's switch to the declaration with `serial`: the host copies its store paths, then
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
    /// The host is copying its store paths from the builder: its system and each app assigned to it.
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
    /// The build of `path`, which the host needs, failed: its [`Build`] has the reason.
    #[error("the build of `{path}` failed")]
    Unbuilt {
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
    const TOPIC: TopicName = TopicName::from_static("locket.switch.v1");
    type Key = Name;

    fn key(&self) -> Name {
        self.host.clone()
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

include!(concat!(env!("OUT_DIR"), "/builder/derivations.rs"));
include!(concat!(env!("OUT_DIR"), "/builder/store.rs"));

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            StorePath 97b293b607ff250a
            Derivation e70e6298352fed90
            PublicKey e00b0efcb6c36303
            Build e5fe1ee55c15fa7c
            Switch ddf7f329a4697ebc
            Stage 847e11635e809ea7
            Add 34dfdb3d8d7db043
            Serve ae7e02864c3264af
        "#]]
        .assert_eq(&schemas!(
            StorePath, Derivation, PublicKey, Build, Switch, Stage, Add, Serve
        ));
    }
}
