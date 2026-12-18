//! A machine's settings: its options of `machine.nix` ([`Settings`]), with its zone ([`Zone`])
//! and the snapshot schedule of its boot disk ([`Schedule`]).
//!
//! ```nix
//! machine.google-cloud = {
//!   account = "acme";
//!   zone = "us-central1-a";
//!   machine-type = "c4a-standard-1";
//!   disk = "50GiB";
//!   snapshots = { every = "1d"; keep = "14d"; };
//! };
//! ```

use std::fmt;
use std::str::FromStr;

use bytesize::ByteSize;
use jiff::{SignedDuration, Span, SpanRelativeTo, SpanRound, Unit};
use locket::schema::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

/// A machine's settings: the `zone` and `machine-type` of its instance, the size of its boot
/// `disk`, and the `snapshots` of its boot disk. An unknown field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
    /// The zone of the instance.
    pub(crate) zone: Zone,
    /// The instance's machine type, as Compute Engine names it: `c4a-standard-1`.
    pub(crate) machine_type: String,
    /// The size of the boot disk, a whole number of GiB. If `None`, the image's size is used.
    #[serde(default, with = "gib", skip_serializing_if = "Option::is_none")]
    pub(crate) disk: Option<ByteSize>,
    /// The snapshot schedule of the boot disk, or `None` if the disk is not snapshotted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snapshots: Option<Schedule>,
}

impl Settings {
    /// Returns the size of the boot disk in GiB, if one is configured.
    pub(crate) fn disk_gib(&self) -> Option<u64> {
        self.disk.map(|disk| disk.as_u64() / gib::GIB)
    }
}

/// Reads a boot disk's size as a whole number of GiB in bytesize's format (`50GiB`), and writes
/// it in GiB: `50 GiB`.
mod gib {
    use bytesize::ByteSize;
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    /// A GiB, the unit Compute Engine sizes a disk in.
    pub(super) const GIB: u64 = 1 << 30;

    /// Reads a size that is a positive whole number of GiB.
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<ByteSize>, D::Error> {
        let text = String::deserialize(deserializer)?;
        match text.parse::<ByteSize>() {
            Ok(size) if size.as_u64() > 0 && size.as_u64().is_multiple_of(GIB) => Ok(Some(size)),
            _ => Err(D::Error::custom(format!(
                "expected a disk of a whole number of GiB, as `50GiB`, found `{text}`"
            ))),
        }
    }

    /// Writes a size in whole GiB.
    pub(super) fn serialize<S: Serializer>(
        size: &Option<ByteSize>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match size {
            Some(size) => serializer.serialize_str(&format!("{} GiB", size.as_u64() / GIB)),
            None => serializer.serialize_none(),
        }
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
    type Err = Error;

    /// Parses `<region>-<letter>`, where the region is lower-case words and digits joined by `-`
    /// and ending in a digit: `us-central1-a`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] for any other text.
    fn from_str(text: &str) -> Result<Zone> {
        let refused = || {
            Error::Reject(format!(
                "expected a zone such as `us-central1-a`, found `{text}`"
            ))
        };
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

/// A boot disk's snapshot schedule: a snapshot every `every` from midnight UTC, each kept for
/// `keep`.
///
/// Its settings configure it as `{ every, keep }`, each a period in jiff's span format. `every` is a
/// whole number of hours that divides a day, or a day (`4h`, `1d`); `keep` is a whole number of
/// days (`14d`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Table", into = "Table")]
pub(crate) struct Schedule {
    every: SignedDuration,
    keep: SignedDuration,
}

/// A schedule as its settings configure it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    every: String,
    keep: String,
}

/// The number of hours in a day.
const DAY: i64 = 24;

impl Schedule {
    /// Returns the schedule of a snapshot every `every`, each kept for `keep`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] if `every` is neither a whole number of hours that divides a day nor a
    /// day, or if `keep` is not a positive whole number of days.
    pub(crate) fn new(every: SignedDuration, keep: SignedDuration) -> Result<Schedule> {
        let hours = every.as_hours();
        if !(hours > 0 && DAY % hours == 0 && every == SignedDuration::from_hours(hours)) {
            return Err(Error::Reject(format!(
                "expected `every` to be a whole number of hours that divides a day, or a day, \
                 found `{every:#}`"
            )));
        }
        let days = keep.as_hours() / DAY;
        let whole = keep == SignedDuration::from_hours(days * DAY);
        if !(days > 0 && whole && u32::try_from(days).is_ok()) {
            return Err(Error::Reject(format!(
                "expected `keep` to be a whole number of days, found `{keep:#}`"
            )));
        }
        Ok(Schedule { every, keep })
    }

    /// Returns the hours between snapshots: 24 for a daily schedule.
    pub(crate) fn hours(self) -> u32 {
        u32::try_from(self.every.as_hours()).expect("a schedule's hours divide a day")
    }

    /// Returns the number of days each snapshot is kept.
    pub(crate) fn days(self) -> u32 {
        u32::try_from(self.keep.as_hours() / DAY).expect("a schedule's days are a `u32`")
    }
}

/// Parses `text` as a period in jiff's span format, with days of 24 hours.
///
/// # Errors
///
/// [`Error::Reject`] if `text` is not a span, or is a span of months or years.
fn period(what: &str, text: &str) -> Result<SignedDuration> {
    let refused = || {
        Error::Reject(format!(
            "expected `{what}` to be a period such as `1d`, found `{text}`"
        ))
    };
    let span: Span = text.parse().map_err(|_| refused())?;
    span.to_duration(SpanRelativeTo::days_are_24_hours())
        .map_err(|_| refused())
}

/// Formats `period` as a jiff span in its largest units, with days of 24 hours: `1d`, `4h`.
fn written(period: SignedDuration) -> String {
    let largest = SpanRound::new().largest(Unit::Day).days_are_24_hours();
    let span = Span::try_from(period).and_then(|span| span.round(largest));
    format!(
        "{:#}",
        span.expect("a schedule's periods are whole hours that a span holds")
    )
}

impl TryFrom<Table> for Schedule {
    type Error = Error;

    fn try_from(Table { every, keep }: Table) -> Result<Schedule> {
        Schedule::new(period("every", &every)?, period("keep", &keep)?)
    }
}

impl From<Schedule> for Table {
    fn from(schedule: Schedule) -> Table {
        Table {
            every: written(schedule.every),
            keep: written(schedule.keep),
        }
    }
}
