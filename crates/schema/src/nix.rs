//! The nix values: a store path, the derivation that builds it, the [`PublicKey`] that verifies what
//! the builder built, and what the makers of builds and systems say of what they found ([`Kept`],
//! [`Systems`]).
//!
//! The declaration names each system and app as a store path and its derivation
//! ([`Built`](crate::declaration::Built)). The [`BUILDER`] keeps the build of each app and of the
//! system of each host of its platform, and each host's `nixos` or `nix-darwin` the apps that the
//! host runs, and the system it runs. Each is a [`Thing`](crate::thing::Thing), whose newest event
//! says what was found of it.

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
use crate::{Name, ParseError, Result};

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

/// The component that builds.
pub const BUILDER: Name = Name::from_static("builder");

/// The component that switches a NixOS host, and places the files of its secrets directory.
pub const NIXOS: Name = Name::from_static("nixos");

/// The component that switches a Mac, and places the files of its secrets directory.
pub const NIX_DARWIN: Name = Name::from_static("nix-darwin");

/// The components that make builds and systems.
pub const MAKERS: [Name; 3] = [BUILDER, NIXOS, NIX_DARWIN];

/// What a maker found of a build, or a derivation, that it keeps in its host's store, as the event of
/// the thing says it. The builder has signed a build that it keeps, for each host to copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    /// The store path.
    pub path: StorePath,
}

/// The name of the thing that is the system of the host that `nixos` or `nix-darwin` runs on.
pub const SYSTEM: &str = "system";

/// What `nixos` or `nix-darwin` found of its host's system, as the event of the thing [`SYSTEM`]
/// says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Systems {
    /// The system that the host runs.
    pub runs: StorePath,
    /// The system that the host's profile names, which it boots.
    pub boots: StorePath,
    /// The system that the host tries: it began to switch to it, and has neither committed to it nor
    /// given up.
    pub tries: Option<StorePath>,
    /// The system that the host gave up last.
    pub refused: Option<Refusal>,
}

/// A system that a host tried and gave up. The host tries it again only for a newer declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// The serial of the declaration that named the system.
    pub serial: u64,
    /// The system.
    pub system: StorePath,
    /// Why the host gave it up.
    pub why: String,
}

impl Systems {
    /// Returns the systems of a host that has switched to `system`.
    #[must_use]
    pub fn of(system: &StorePath) -> Systems {
        Systems {
            runs: system.clone(),
            boots: system.clone(),
            tries: None,
            refused: None,
        }
    }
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
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "`{program}` {status}{}",
    if output.is_empty() { String::new() } else { format!(": {output}") }
)]
pub struct Exited {
    /// The program.
    pub program: String,
    /// How it ended.
    pub status: Exit,
    /// The last lines written to standard error: nix's error messages, and any other lines.
    pub output: String,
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
            Add 34dfdb3d8d7db043
            Serve ae7e02864c3264af
        "#]]
        .assert_eq(&schemas!(StorePath, Derivation, PublicKey, Add, Serve));
    }
}
