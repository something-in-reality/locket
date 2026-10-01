//! [`StorePath`]: a path in the nix store, its [`Digest`] and its name.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{Error, Result};

/// The directory the store is mounted at.
const STORE_DIR: &str = "/nix/store";

/// The longest name a store path carries.
const MAX_NAME: usize = 211;

/// The characters a store path name holds beyond ASCII letters and digits.
const PUNCTUATION: [char; 6] = ['+', '-', '.', '_', '?', '='];

/// The twenty bytes that name a store path, written as 32 characters of nix's base32.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Digest([u8; 20]);

impl Digest {
    /// Returns the digest's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }
}

impl FromStr for Digest {
    type Err = Error;

    /// Parses 32 characters of nix's base32.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the text is anything else.
    fn from_str(text: &str) -> Result<Self> {
        (text.len() == 32)
            .then(|| nix_base32::from_nix_base32(text))
            .flatten()
            .and_then(|bytes| <[u8; 20]>::try_from(bytes).ok())
            .map(Digest)
            .ok_or_else(|| Error::value("a store path digest of 32 nix base32 characters", text))
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&nix_base32::to_nix_base32(&self.0))
    }
}

/// A path in the store, `/nix/store/<digest>-<name>`.
///
/// `Display` and `FromStr` are the absolute path, as nix prints one; [`StorePath::base_name`] and
/// [`StorePath::from_base_name`] are `<digest>-<name>`, as a narinfo's `References` line writes
/// one. Paths order as their text does.
///
/// # Examples
///
/// ```
/// use nix::StorePath;
///
/// let path: StorePath = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello-2.12".parse()?;
/// assert_eq!(path.name(), "hello-2.12");
/// assert_eq!(path.base_name(), "7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello-2.12");
/// # Ok::<(), nix::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StorePath {
    digest: Digest,
    name: String,
}

impl StorePath {
    /// Returns the digest that names the path.
    #[must_use]
    pub fn digest(&self) -> &Digest {
        &self.digest
    }

    /// Returns the name after the digest.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns `<digest>-<name>`.
    #[must_use]
    pub fn base_name(&self) -> String {
        format!("{}-{}", self.digest, self.name)
    }

    /// Parses `<digest>-<name>`.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the digest is not 32 characters of nix's base32 or the name breaks
    /// nix's grammar.
    pub fn from_base_name(text: &str) -> Result<Self> {
        let expected = "a store path's base name, `<digest>-<name>`";
        let (digest, name) = text
            .split_at_checked(32)
            .and_then(|(digest, rest)| Some((digest, rest.strip_prefix('-')?)))
            .ok_or_else(|| Error::value(expected, text))?;
        let named = !name.is_empty()
            && name.len() <= MAX_NAME
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || PUNCTUATION.contains(&c));
        if !named {
            return Err(Error::value(expected, text));
        }
        Ok(StorePath {
            digest: digest.parse()?,
            name: name.to_owned(),
        })
    }
}

impl FromStr for StorePath {
    type Err = Error;

    /// Parses `/nix/store/<digest>-<name>`.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the text is no path directly inside the store.
    fn from_str(text: &str) -> Result<Self> {
        text.strip_prefix(STORE_DIR)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|base| !base.contains('/'))
            .ok_or_else(|| Error::value("a store path, `/nix/store/<digest>-<name>`", text))
            .and_then(StorePath::from_base_name)
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{STORE_DIR}/{}-{}", self.digest, self.name)
    }
}

impl From<&StorePath> for PathBuf {
    fn from(path: &StorePath) -> Self {
        PathBuf::from(path.to_string())
    }
}

impl Serialize for StorePath {
    /// Writes the absolute path.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for StorePath {
    /// Reads the absolute path.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<str>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_path_is_the_store_dir_a_digest_and_a_name() {
        let text = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello-2.12";
        let path: StorePath = text.parse().expect("a store path");
        assert_eq!(path.to_string(), text);
        assert_eq!(
            path.digest().to_string(),
            "7dcp118s2w5k5h55n3a8w8vyxyj1yyli"
        );
        for wrong in [
            "7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-hello/bin",
            "/nix/store/edcp118s2w5k5h55n3a8w8vyxyj1yyli-hello",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-.hidden",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-a b",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli",
        ] {
            assert!(wrong.parse::<StorePath>().is_err(), "{wrong}");
        }
    }
}
