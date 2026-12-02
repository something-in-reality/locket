//! [`PathInfo`], what a copy of a store path carries, and [`ContentAddress`], the address of a
//! path its contents determine.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::nar_hash::NarHash;
use crate::store_path::StorePath;

/// A store path and the part of its store record that a copy carries.
///
/// [`Daemon::query_path_info`](crate::Daemon::query_path_info) reads one;
/// [`Daemon::add_to_store_nar`](crate::Daemon::add_to_store_nar) adds the path it describes, with
/// its content address and signatures, so the store it is added to can copy it on as nix copies
/// a path whose contents determine it or a key signed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PathInfo {
    /// The path.
    pub store_path: StorePath,
    /// The SHA-256 hash of its NAR.
    pub nar_hash: NarHash,
    /// The length of its NAR, in bytes.
    pub nar_size: u64,
    /// The paths it refers to, itself included if it refers to itself.
    pub references: BTreeSet<StorePath>,
    /// Its content address, for a path its contents determine, as a source or a fixed-output
    /// derivation's output is.
    pub ca: Option<ContentAddress>,
    /// Its signatures, each `<key name>:<base64 signature>`.
    pub signatures: BTreeSet<String>,
}

/// The content address of a store path, in nix's text form: `text:<hash>` for a text file such
/// as a `.drv`, and `fixed:<hash>` or `fixed:r:<hash>` for a file or a tree its NAR hashes.
///
/// # Examples
///
/// ```
/// let ca: nix::ContentAddress = "fixed:r:sha256:1b8m03r63zqhnjf7l5wnldhh7c134ap5vpj0850ymkq1iyzicy5s".parse()?;
/// assert_eq!(ca.to_string(), "fixed:r:sha256:1b8m03r63zqhnjf7l5wnldhh7c134ap5vpj0850ymkq1iyzicy5s");
/// assert!("sha256:1b8m03r63zqhnjf7l5wnldhh7c134ap5vpj0850ymkq1iyzicy5s".parse::<nix::ContentAddress>().is_err());
/// # Ok::<(), nix::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ContentAddress(String);

impl FromStr for ContentAddress {
    type Err = Error;

    /// Parses `text:<algorithm>:<hash>` or `fixed:[r:]<algorithm>:<hash>`.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is neither.
    fn from_str(text: &str) -> Result<Self> {
        let hash = text
            .strip_prefix("text:")
            .or_else(|| text.strip_prefix("fixed:r:"))
            .or_else(|| text.strip_prefix("fixed:"));
        match hash.and_then(|hash| hash.split_once(':')) {
            Some((algorithm, digest)) if !algorithm.is_empty() && !digest.is_empty() => {
                Ok(ContentAddress(text.to_owned()))
            }
            _ => Err(Error::value(
                "a content address, `text:<algorithm>:<hash>` or `fixed:[r:]<algorithm>:<hash>`",
                text,
            )),
        }
    }
}

impl TryFrom<String> for ContentAddress {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<ContentAddress> for String {
    fn from(ca: ContentAddress) -> String {
        ca.0
    }
}

impl fmt::Display for ContentAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
