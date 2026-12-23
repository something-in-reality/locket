//! A machine's settings, the options of `machine.nix` less its account ([`Settings`]).

use std::fmt;
use std::str::FromStr;

use bytesize::ByteSize;
use locket::schema::ParseError;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeFromStr, SerializeDisplay};

/// The settings of a machine: `{ zone = "us-central1-a"; machine-type = "c4a-standard-1"; disk = "50GiB"; }`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
    /// The zone of the instance.
    pub(crate) zone: Zone,
    /// The instance's machine type, as Compute Engine names it.
    pub(crate) machine_type: String,
    /// The size of the boot disk in GiB, or `None` for the image's.
    #[serde(default, deserialize_with = "gib")]
    pub(crate) disk: Option<u64>,
}

/// Reads a size that is a positive whole number of GiB, the unit in which Compute Engine sizes a disk, or
/// null.
fn gib<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    const GIB: u64 = 1 << 30;
    let Some(text) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    match text.parse::<ByteSize>().map(|size| size.as_u64()) {
        Ok(size) if size > 0 && size.is_multiple_of(GIB) => Ok(Some(size / GIB)),
        _ => Err(D::Error::custom(format!(
            "expected a disk of a whole number of GiB, as `50GiB`, found `{text}`"
        ))),
    }
}

/// A Compute Engine zone, `<region>-<letter>`: `us-central1-a`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub(crate) struct Zone(String);

impl Zone {
    /// Returns the zone's region: `us-central1`.
    pub(crate) fn region(&self) -> &str {
        self.0
            .rsplit_once('-')
            .map_or(&self.0, |(region, _)| region)
    }

    /// Returns the zone's name.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Zone {
    type Err = ParseError;

    /// Parses `<region>-<letter>`, where the region is lower-case words and digits joined by `-`
    /// and ending in a digit: `us-central1-a`.
    ///
    /// # Errors
    ///
    /// Returns a [`ParseError`] for any other text.
    fn from_str(text: &str) -> Result<Zone, ParseError> {
        let refused = || ParseError::new("zone: `<region>-<letter>`, as `us-central1-a`", text);
        let (region, letter) = text.rsplit_once('-').ok_or_else(refused)?;
        let word = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        };
        let letter = letter.len() == 1 && letter.chars().all(|c| c.is_ascii_lowercase());
        let region = region.contains('-')
            && region.split('-').all(word)
            && region.ends_with(|c: char| c.is_ascii_digit());
        if letter && region {
            Ok(Zone(text.to_owned()))
        } else {
            Err(refused())
        }
    }
}

impl fmt::Display for Zone {
    /// Writes the zone's name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
