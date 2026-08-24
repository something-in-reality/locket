//! The nix store: the directory every path sits in, the digest that names one,
//! and the path itself. The log carries store paths, so the crate that owns
//! the wire owns their grammar.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::error::{Error, Result};

/// The directory the store is mounted at.
///
/// A constant rather than a field: belmont builds, ships and converges one
/// store, and a path that named another would be a path no host could realise.
pub const STORE_DIR: &str = "/nix/store";

/// The longest name a store path carries.
const MAX_NAME: usize = 211;

/// The characters a store path name is spelled from, beyond the alphanumerics.
const NAME_PUNCTUATION: [char; 6] = ['+', '-', '.', '_', '?', '='];

/// The twenty bytes that name a store path: a truncated SHA-256 over the
/// path's inputs.
///
/// [`Display`](fmt::Display) is the thirty-two nixbase32 characters, which is
/// what a narinfo route and a store index key carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Digest([u8; Digest::LEN]);

impl Digest {
    /// The bytes a digest is.
    pub const LEN: usize = 20;

    /// The nixbase32 characters a digest is written as.
    pub const TEXT_LEN: usize = 32;

    /// Returns the bytes themselves.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; Digest::LEN] {
        &self.0
    }
}

impl From<[u8; Digest::LEN]> for Digest {
    fn from(bytes: [u8; Digest::LEN]) -> Self {
        Digest(bytes)
    }
}

impl FromStr for Digest {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        // Only nixbase32 spells a digest: every other encoding of twenty bytes
        // is a different length, and a store path is written one way.
        (text.len() == Digest::TEXT_LEN)
            .then(|| nix_base32::from_nix_base32(text))
            .flatten()
            .and_then(|bytes| <[u8; Digest::LEN]>::try_from(bytes).ok())
            .map(Digest)
            .ok_or_else(|| Error::value("a store path digest, as 32 nixbase32 characters", text))
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&nix_base32::to_nix_base32(&self.0))
    }
}

/// A path in the store: its digest and its name.
///
/// [`Display`](fmt::Display) and [`FromStr`] are the absolute path, which is
/// what nix prints and what a `StorePath` narinfo line carries;
/// [`base_name`](StorePath::base_name) and
/// [`from_base_name`](StorePath::from_base_name) are `<digest>-<name>`, which
/// is what a `References` line carries.
///
/// Ordering is the ordering of the text, because the digest is fixed-width and
/// leads.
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

    /// Returns the name behind the digest.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns `<digest>-<name>`, the path's name inside the store.
    ///
    /// A borrow that writes itself, so a caller rendering many of them into
    /// one text allocates for none of them.
    #[must_use]
    pub fn base_name(&self) -> BaseName<'_> {
        BaseName(self)
    }

    /// Returns the path `text` names, as `<digest>-<name>`.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the digest is not thirty-two nixbase32 characters
    /// or the name is not one nix spells.
    pub fn from_base_name(text: &str) -> Result<Self> {
        let expected = "a store path, as `<digest>-<name>`";
        let (digest, name) = text
            .split_at_checked(Digest::TEXT_LEN)
            .filter(|(_, rest)| rest.starts_with('-'))
            .ok_or_else(|| Error::value(expected, text))?;
        let name = &name[1..];
        if !spells_a_name(name) {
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

    fn from_str(text: &str) -> Result<Self> {
        text.strip_prefix(STORE_DIR)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|base| !base.contains('/'))
            .ok_or_else(|| Error::value("a store path, as `/nix/store/<digest>-<name>`", text))
            .and_then(StorePath::from_base_name)
    }
}

impl TryFrom<&Path> for StorePath {
    type Error = Error;

    fn try_from(path: &Path) -> Result<Self> {
        path.to_str()
            .ok_or_else(|| {
                Error::value(
                    "a store path, as `/nix/store/<digest>-<name>`",
                    path.to_string_lossy(),
                )
            })?
            .parse()
    }
}

impl From<&StorePath> for PathBuf {
    fn from(path: &StorePath) -> Self {
        PathBuf::from(path.to_string())
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{STORE_DIR}/{}", self.base_name())
    }
}

/// A store path's `<digest>-<name>`, borrowed from the path it names.
///
/// [`Display`](fmt::Display) writes it into whatever text is being built;
/// `to_string` takes the owned copy where a caller needs one.
#[derive(Debug, Clone, Copy)]
pub struct BaseName<'a>(&'a StorePath);

impl fmt::Display for BaseName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.0.digest, self.0.name)
    }
}

/// Returns whether `name` is a store path name: at least one character, at
/// most [`MAX_NAME`], no leading period, and alphanumerics and
/// [`NAME_PUNCTUATION`] only.
fn spells_a_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || NAME_PUNCTUATION.contains(&c))
}

impl<'de> serde::Deserialize<'de> for StorePath {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'_, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "7dcp118s2w5k5h55n3a8w8vyxyj1yyli-belmont-fixture";

    #[test]
    fn a_store_path_round_trips_through_its_absolute_spelling() {
        let path: StorePath = format!("{STORE_DIR}/{BASE}").parse().expect("a store path");
        assert_eq!(path.to_string(), format!("{STORE_DIR}/{BASE}"));
        assert_eq!(path.base_name().to_string(), BASE);
        assert_eq!(path.name(), "belmont-fixture");
        assert_eq!(
            path.digest().to_string(),
            "7dcp118s2w5k5h55n3a8w8vyxyj1yyli"
        );
        assert_eq!(StorePath::from_base_name(BASE).expect("a store path"), path);
        assert_eq!(PathBuf::from(&path), Path::new(STORE_DIR).join(BASE));
        assert_eq!(
            StorePath::try_from(Path::new(STORE_DIR).join(BASE).as_path()).expect("a store path"),
            path
        );
    }

    // The digest is the twenty bytes, whatever the text around it says.
    #[test]
    fn a_digest_is_twenty_bytes() {
        let digest: Digest = "7dcp118s2w5k5h55n3a8w8vyxyj1yyli"
            .parse()
            .expect("a digest");
        assert_eq!(digest.as_bytes().len(), Digest::LEN);
        assert_eq!(Digest::from(*digest.as_bytes()), digest);
        assert_eq!(digest.to_string().len(), Digest::TEXT_LEN);
    }

    // A digest is written one way, so the other encodings of twenty bytes are
    // not a second spelling of one.
    #[test]
    fn a_digest_is_only_nixbase32() {
        for wrong in [
            "",
            "7dcp118s2w5k5h55n3a8w8vyxyj1yyl",
            "7dcp118s2w5k5h55n3a8w8vyxyj1yylii",
            // `e`, `o`, `u` and `t` are the four letters nix's alphabet omits.
            "edcp118s2w5k5h55n3a8w8vyxyj1yyli",
            "0011223344556677889900112233445566778899",
        ] {
            let err = wrong.parse::<Digest>().expect_err(wrong).to_string();
            assert!(err.contains("32 nixbase32 characters"), "{err}");
        }
    }

    #[test]
    fn a_path_outside_the_store_is_no_store_path() {
        for wrong in [
            "7dcp118s2w5k5h55n3a8w8vyxyj1yyli-name",
            "/nix/store",
            "/nix/store/",
            "/other/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-name",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-name/bin/thing",
        ] {
            assert!(wrong.parse::<StorePath>().is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_name_is_held_to_nixs_grammar() {
        let digest = "7dcp118s2w5k5h55n3a8w8vyxyj1yyli";
        for name in ["a", "hello-1.0", "x+y_z?w=v", &"n".repeat(MAX_NAME)] {
            let text = format!("{digest}-{name}");
            assert_eq!(
                StorePath::from_base_name(&text)
                    .expect(&text)
                    .base_name()
                    .to_string(),
                text
            );
        }
        for name in [
            "",
            ".hidden",
            "with space",
            "with/slash",
            &"n".repeat(MAX_NAME + 1),
        ] {
            let text = format!("{digest}-{name}");
            assert!(StorePath::from_base_name(&text).is_err(), "{text}");
        }
        // The separator is required: a digest alone is no store path.
        assert!(StorePath::from_base_name(digest).is_err());
    }

    // The map a closure is read into is ordered by the text of its paths, which
    // is what `nix path-info` prints and what a cache lists.
    #[test]
    fn store_paths_order_as_their_text_does() {
        let mut paths: Vec<StorePath> = [
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-b",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-a",
            "/nix/store/00000000000000000000000000000000-z",
        ]
        .iter()
        .map(|text| text.parse().expect("a store path"))
        .collect();
        paths.sort();
        let mut text: Vec<String> = paths.iter().map(ToString::to_string).collect();
        let sorted = {
            let mut sorted = text.clone();
            sorted.sort();
            sorted
        };
        assert_eq!(text, sorted);
        text.dedup();
        assert_eq!(text.len(), 3);
    }
}
