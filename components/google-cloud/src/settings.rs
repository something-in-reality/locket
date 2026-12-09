//! A machine's settings: the table `locket.toml` states under `google-cloud` ([`Settings`]), with
//! its zone ([`Zone`]) and its boot disk's snapshot schedule ([`Schedule`]).
//!
//! ```toml
//! machine = { google-cloud = { zone = "us-central1-a", machine-type = "c4a-standard-1", disk = "50GiB", snapshots = { every = "1d", keep = "14d" } } }
//! ```

use std::fmt;
use std::str::FromStr;

use bytesize::ByteSize;
use jiff::{SignedDuration, Span, SpanRelativeTo, SpanRound, Unit};
use locket::schema::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

/// A machine's settings: its instance's `zone` and `machine-type`, the size of its boot `disk`,
/// and its boot disk's `snapshots`. A field it does not know is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
    /// The zone its instance is in.
    pub(crate) zone: Zone,
    /// Its instance's machine type, in Compute Engine's name: `c4a-standard-1`.
    pub(crate) machine_type: String,
    /// The size of its boot disk, a whole number of GiB; its image's where none is stated.
    #[serde(default, with = "gib", skip_serializing_if = "Option::is_none")]
    pub(crate) disk: Option<ByteSize>,
    /// Its boot disk's snapshot schedule; none where its disk is not snapshotted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snapshots: Option<Schedule>,
}

impl Settings {
    /// Returns the size of the boot disk in GiB, where one is stated.
    pub(crate) fn disk_gib(&self) -> Option<u64> {
        self.disk.map(|disk| disk.as_u64() / gib::GIB)
    }
}

/// Reads a boot disk's size, a whole number of GiB as bytesize reads a size (`50GiB`), and
/// writes it in GiB: `50 GiB`.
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

    /// Parses `<region>-<letter>`, the region lower-case words and digits joined by `-` and
    /// ending in a digit: `us-central1-a`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] for other text.
    fn from_str(text: &str) -> Result<Zone> {
        let refused = || {
            Error::Reject(format!(
                "expected a zone, `<region>-<letter>` as `us-central1-a`, found `{text}`"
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
/// A table states it as `{ every, keep }`, each a period as jiff reads a span: `every` a whole
/// number of hours that divides a day, or a day (`4h`, `1d`); `keep` a whole number of days
/// (`14d`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Stated", into = "Stated")]
pub(crate) struct Schedule {
    every: SignedDuration,
    keep: SignedDuration,
}

/// A schedule as a table states it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    every: String,
    keep: String,
}

/// The hours of a day.
const DAY: i64 = 24;

impl Schedule {
    /// Returns the schedule of a snapshot every `every`, each kept for `keep`.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where `every` is not a whole number of hours that divides a day, nor a
    /// day, or `keep` is not a positive whole number of days.
    pub(crate) fn new(every: SignedDuration, keep: SignedDuration) -> Result<Schedule> {
        let hours = every.as_hours();
        if !(hours > 0 && DAY % hours == 0 && every == SignedDuration::from_hours(hours)) {
            return Err(Error::Reject(format!(
                "expected snapshots every whole number of hours that divides a day, or a day, \
                 found every `{every:#}`"
            )));
        }
        let days = keep.as_hours() / DAY;
        let whole = keep == SignedDuration::from_hours(days * DAY);
        if !(days > 0 && whole && u32::try_from(days).is_ok()) {
            return Err(Error::Reject(format!(
                "expected snapshots kept a whole number of days, found keep `{keep:#}`"
            )));
        }
        Ok(Schedule { every, keep })
    }

    /// Returns the hours between snapshots: 24 for a daily schedule.
    pub(crate) fn hours(self) -> u32 {
        u32::try_from(self.every.as_hours()).expect("a schedule's hours divide a day")
    }

    /// Returns the days each snapshot is kept.
    pub(crate) fn days(self) -> u32 {
        u32::try_from(self.keep.as_hours() / DAY).expect("a schedule's days are a `u32`")
    }
}

/// Returns the period `text` states, a span as jiff reads one, its days 24 hours.
///
/// # Errors
///
/// [`Error::Reject`] for text that is no span, or a span of months or years.
fn period(what: &str, text: &str) -> Result<SignedDuration> {
    let refused = || {
        Error::Reject(format!(
            "expected `{what}` a period, as `1d`, found `{text}`"
        ))
    };
    let span: Span = text.parse().map_err(|_| refused())?;
    span.to_duration(SpanRelativeTo::days_are_24_hours())
        .map_err(|_| refused())
}

/// Returns `period` as jiff writes a span in its largest units, days of 24 hours: `1d`, `4h`.
fn written(period: SignedDuration) -> String {
    let largest = SpanRound::new().largest(Unit::Day).days_are_24_hours();
    let span = Span::try_from(period).and_then(|span| span.round(largest));
    format!(
        "{:#}",
        span.expect("a schedule's periods are whole hours that a span holds")
    )
}

impl TryFrom<Stated> for Schedule {
    type Error = Error;

    fn try_from(Stated { every, keep }: Stated) -> Result<Schedule> {
        Schedule::new(period("every", &every)?, period("keep", &keep)?)
    }
}

impl From<Schedule> for Stated {
    fn from(schedule: Schedule) -> Stated {
        Stated {
            every: written(schedule.every),
            keep: written(schedule.keep),
        }
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::provider::machine::{Machine, Platform, Ports};

    use super::*;

    /// Returns the settings the table `table` states.
    fn read(table: &str) -> Result<Settings> {
        provider::settings(&Machine {
            host: "forge".into(),
            platform: Platform::Aarch64Linux,
            settings: table.into(),
            image: "aarch64-linux.raw.zst".into(),
            credential: Vec::new(),
            addresses: Vec::new(),
            ports: Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        })
    }

    // A machine's table states its zone and machine type, a disk of whole GiB and a schedule of
    // periods, and reads as typed values; it is written as a table that reads as them again.
    #[test]
    fn a_machine_s_table_reads_as_compute_engine_takes_it() {
        let settings = read(
            r#"{ zone = "australia-southeast1-b", machine-type = "c4a-standard-1", disk = "50GiB", snapshots = { every = "1d", keep = "14d" } }"#,
        )
        .expect("the settings");
        assert_eq!(settings.zone.region(), "australia-southeast1");
        assert_eq!(settings.disk_gib(), Some(50));
        let schedule = settings.snapshots.expect("a schedule");
        assert_eq!((schedule.hours(), schedule.days()), (24, 14));
        let written = provider::written(&settings);
        expect_test::expect![[r#"{ zone = "australia-southeast1-b", machine-type = "c4a-standard-1", disk = "50 GiB", snapshots = { every = "1d", keep = "14d" } }"#]]
            .assert_eq(&written);
        assert_eq!(read(&written), Ok(settings));
        let hourly = read(
            r#"{ zone = "us-central1-a", machine-type = "e2-micro", snapshots = { every = "4h", keep = "2w" } }"#,
        )
        .expect("the settings");
        let schedule = hourly.snapshots.expect("a schedule");
        assert_eq!((schedule.hours(), schedule.days()), (4, 14));
        assert_eq!(hourly.disk, None);
    }

    // A field the grammar does not know, a zone that is not `<region>-<letter>`, a disk of no
    // whole GiB, and a schedule whose snapshots do not divide a day or are not kept whole days,
    // are refused.
    #[test]
    fn a_table_out_of_the_grammar_is_refused() {
        let table = |fields: &str| format!(r#"{{ machine-type = "e2-micro", {fields} }}"#);
        for fields in [
            r#"zone = "us-central1-a", cores = 4"#,
            r#"zone = "us-central1""#,
            r#"zone = "US-central1-a""#,
            r#"zone = "us-central1-a", disk = "10.5GiB""#,
            r#"zone = "us-central1-a", disk = "50GB""#,
            r#"zone = "us-central1-a", disk = "0GiB""#,
            r#"zone = "us-central1-a", disk = 50"#,
            r#"zone = "us-central1-a", snapshots = { every = "5h", keep = "14d" }"#,
            r#"zone = "us-central1-a", snapshots = { every = "2d", keep = "14d" }"#,
            r#"zone = "us-central1-a", snapshots = { every = "90m", keep = "14d" }"#,
            r#"zone = "us-central1-a", snapshots = { every = "1d", keep = "36h" }"#,
            r#"zone = "us-central1-a", snapshots = { every = "1d", keep = "1mo" }"#,
            r#"zone = "us-central1-a", snapshots = { every = "1d" }"#,
            r#"zone = "us-central1-a", snapshots = { every = "1d", keep = "14d", at = "02:00" }"#,
        ] {
            let refused = read(&table(fields));
            assert!(
                matches!(refused, Err(Error::Reject(_))),
                "{fields}: {refused:?}"
            );
        }
    }
}
