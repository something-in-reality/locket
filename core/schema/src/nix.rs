//! Store paths, the key that signs builds, and what the controllers of builds and systems say of
//! what they found ([`Kept`], [`Systems`]).

use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::kernel::Exit;
use crate::{Name, ParseError, Result};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
#[serde(try_from = "String", into = "String")]
pub struct StorePath(String);

pub const STORE: &str = "/nix/store";

/// The most store paths given to one `nix-store` command, for the system's limit of arguments.
pub const BATCH: usize = 1024;

/// Nix's base-32 alphabet, in order of value.
pub const BASE32: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

const HASH_PART: usize = 32;

impl StorePath {
    /// Returns the `<hash part>` of `/nix/store/<hash part>-<name>`.
    #[must_use]
    pub fn hash_part(&self) -> &str {
        &self.0[STORE.len() + 1..][..HASH_PART]
    }

    /// Returns the `<name>` of `/nix/store/<hash part>-<name>`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.0[STORE.len() + 1 + HASH_PART + 1..]
    }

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

    fn from_str(s: &str) -> Result<StorePath, ParseError> {
        StorePath::try_from(s.to_owned())
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl proptest::arbitrary::Arbitrary for StorePath {
    type Parameters = ();
    type Strategy = proptest::strategy::BoxedStrategy<StorePath>;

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

/// What a NixOS system boots and mounts, by the names of its bootspec (RFC 0125). A host restarts to
/// switch to a system that boots something else, or lacks one of its mounts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Boots {
    pub kernel: Option<String>,
    pub initrd: Option<String>,
    pub kernel_params: Vec<String>,
    /// The text of `/etc/fstab`.
    pub fstab: String,
}

/// The name of the builder's ed25519 key that signs what it builds.
pub const SIGNER: &str = "builds";

/// A key that signs builds, written `<name>:<key>` in base64, as nix's `trusted-public-keys` lists
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    pub name: String,
    pub key: [u8; 32],
}

impl PublicKey {
    /// Returns the public key of the ed25519 key `secret`.
    #[must_use]
    pub fn of(name: String, secret: &[u8; 32]) -> PublicKey {
        let key = SigningKey::from_bytes(secret).verifying_key().to_bytes();
        PublicKey { name, key }
    }

    /// Returns the key as `nix store sign` reads it: the name, `:`, and the secret then the public
    /// key in base64.
    #[must_use]
    pub fn secret(&self, secret: &[u8; 32]) -> Zeroizing<String> {
        let pair = Zeroizing::new([*secret, self.key].concat());
        let encoded = Zeroizing::new(STANDARD.encode(&*pair));
        Zeroizing::new(format!("{}:{}", self.name, *encoded))
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.name, STANDARD.encode(self.key))
    }
}

impl FromStr for PublicKey {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<PublicKey, ParseError> {
        let key = text.split_once(':').and_then(|(name, key)| {
            let key = STANDARD.decode(key).ok()?.try_into().ok()?;
            let name = name.to_owned();
            Some(PublicKey { name, key })
        });
        key.ok_or_else(|| ParseError::new("a public key of nix's: `<name>:<base64>`", text))
    }
}

/// The component that builds.
pub const BUILDER: Name = Name::from_static("builder");

/// The component that switches a NixOS host, and places its files.
pub const NIXOS: Name = Name::from_static("nixos");

/// The component that switches a Mac, and places its files.
pub const NIX_DARWIN: Name = Name::from_static("nix-darwin");

/// What a controller found of a build that it keeps in its host's store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub path: StorePath,
}

/// The name of the resource that is a host's system.
pub const SYSTEM: &str = "system";

/// What `nixos` or `nix-darwin` found of its host's system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Systems {
    pub runs: StorePath,
    /// What the host's profile names.
    pub boots: StorePath,
    /// The system that the host has begun to switch to, and has neither committed to nor given up.
    pub tries: Option<StorePath>,
    pub refused: Option<Refusal>,
}

/// A system that a host gave up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub serial: u64,
    pub system: StorePath,
    pub why: String,
}

impl Systems {
    /// Returns whether the host has yet to begin its switch to `system`.
    #[must_use]
    pub fn begins(&self, system: &StorePath) -> bool {
        self.runs != *system && self.tries.as_ref() != Some(system)
    }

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

pub const LINES: usize = 25;

/// Returns the last [`LINES`] of `lines` that are not blank, joined by newlines.
pub fn tail<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
    let lines = lines.into_iter().filter(|line| !line.trim().is_empty());
    let lines: Vec<&str> = lines.collect();
    lines[lines.len().saturating_sub(LINES)..].join("\n")
}

/// A program that did not exit with status 0.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "`{program}` {status}{}",
    if output.is_empty() { String::new() } else { format!(": {output}") }
)]
pub struct Exited {
    pub program: String,
    pub status: Exit,
    /// The last lines of its standard error.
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
            Add 34dfdb3d8d7db043
            Serve ae7e02864c3264af
        "#]]
        .assert_eq(&schemas!(StorePath, Add, Serve));
    }
}
