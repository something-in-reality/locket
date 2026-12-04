//! What the declaration states of Google Cloud: a project's file ([`Project`]); what a cloud
//! host's `system` and its firewall state of its instance ([`Zone`], [`Port`], [`Protocol`],
//! [`Architecture`], [`Schedule`], [`SnapshotName`]); the buckets a host writes to ([`Bucket`]);
//! and the bucket that backs a locket's store.

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use jiff::{SignedDuration, Span, SpanRelativeTo};
use nix::Platform;
use serde::{Deserialize, Deserializer};

use crate::error::Error;

/// Returns the bucket that backs the blob store of the store hosts of `locket` in `project`:
/// `<project>-<locket>`.
#[must_use]
pub fn bucket(project: &str, locket: &str) -> String {
    format!("{project}-{locket}")
}

/// The longest name Compute Engine and Cloud Storage take.
pub const LONGEST: usize = 63;

/// A project's file, `accounts/google-cloud/<project>.toml`: the project's number and, when its
/// cost is read, its billing account's cost export. A project declares nothing else of its own:
/// the locket's hosts that run in it declare its objects.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    /// The project's number, which Google names it by beside its id: the audience of a host's
    /// tokens and the principal a bucket grants its role name it.
    pub number: u64,
    /// `billing-export`: the BigQuery dataset its billing account exports detailed usage cost
    /// to.
    #[serde(default, rename = "billing-export")]
    pub billing_export: Option<Dataset>,
}

/// The BigQuery dataset a billing account exports its cost to, `<project>.<dataset>`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Dataset {
    /// The project that holds the dataset, in which a query of it runs.
    pub project: String,
    /// The dataset's name.
    pub dataset: String,
}

impl FromStr for Dataset {
    type Err = Error;

    /// Reads `<project>.<dataset>`: a project's id, which may hold a dot of its domain, and the
    /// dataset's name, which holds none.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] for any other text.
    fn from_str(text: &str) -> Result<Dataset, Error> {
        match text.rsplit_once('.') {
            Some((project, dataset)) if !project.is_empty() && !dataset.is_empty() => Ok(Dataset {
                project: project.to_owned(),
                dataset: dataset.to_owned(),
            }),
            _ => Err(Error::declared(format!(
                "invalid billing export `{text}`: expected `<project>.<dataset>`"
            ))),
        }
    }
}

impl TryFrom<String> for Dataset {
    type Error = Error;

    fn try_from(text: String) -> Result<Dataset, Error> {
        text.parse()
    }
}

impl fmt::Display for Dataset {
    /// Writes `<project>.<dataset>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.project, self.dataset)
    }
}

/// The hours in a day, the cycle of a daily schedule.
const DAY: u32 = 24;

/// A host's snapshot schedule: its boot disk is snapshotted every `hours` from midnight UTC, a
/// divisor of a day, and each snapshot is kept `days`.
///
/// The `system` table states it as `snapshots = { every, keep }`: `every` is `1h` to `12h`
/// dividing a day, or `1d`; `keep` is whole days, as `14d`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "StatedSchedule")]
pub struct Schedule {
    /// The hours between snapshots.
    pub hours: u32,
    /// The days each snapshot is kept.
    pub days: u32,
}

/// A schedule as the `system` table states it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatedSchedule {
    every: String,
    keep: String,
}

impl TryFrom<StatedSchedule> for Schedule {
    type Error = Error;

    fn try_from(StatedSchedule { every, keep }: StatedSchedule) -> Result<Schedule, Error> {
        let hours = match every.strip_suffix('h').map(str::parse::<u32>) {
            Some(Ok(hours)) if hours > 0 && hours < DAY && DAY.is_multiple_of(hours) => hours,
            _ if every == "1d" => DAY,
            _ => {
                return Err(Error::declared(format!(
                    "invalid snapshot interval `{every}`: expected `1h` to `12h` dividing a day, \
                     or `1d`"
                )));
            }
        };
        let days = match keep.strip_suffix('d').map(str::parse::<u32>) {
            Some(Ok(days)) if days > 0 => days,
            _ => {
                return Err(Error::declared(format!(
                    "invalid snapshot retention `{keep}`: expected whole days, as `14d`"
                )));
            }
        };
        Ok(Schedule { hours, days })
    }
}

/// The name of a snapshot of a project, as Compute Engine names one: a lower-case letter, then
/// lower-case letters, digits and `-`, ending in no `-`, at most [`LONGEST`] characters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct SnapshotName(String);

impl FromStr for SnapshotName {
    type Err = Error;

    /// # Errors
    ///
    /// [`Error::Declared`] for any other text.
    fn from_str(text: &str) -> Result<SnapshotName, Error> {
        let valid = text.len() <= LONGEST
            && text.starts_with(|c: char| c.is_ascii_lowercase())
            && !text.ends_with('-')
            && text
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if valid {
            Ok(SnapshotName(text.to_owned()))
        } else {
            Err(Error::declared(format!(
                "invalid snapshot `{text}`: expected a Compute Engine name, a lower-case letter \
                 then lower-case letters, digits and `-`"
            )))
        }
    }
}

impl TryFrom<String> for SnapshotName {
    type Error = Error;

    fn try_from(text: String) -> Result<SnapshotName, Error> {
        text.parse()
    }
}

impl fmt::Display for SnapshotName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A bucket a host writes to, `locket.buckets.<name>`: the project that holds it, and how often
/// the host writes a snapshot to it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    /// The project that holds it, declared as `accounts/google-cloud/<project>.toml`.
    pub project: String,
    /// How often the host writes a snapshot, a positive span in jiff's friendly format, days of
    /// 24 hours, as `1d`.
    #[serde(deserialize_with = "interval")]
    pub every: SignedDuration,
}

/// Reads a positive span in jiff's friendly format, days of 24 hours.
fn interval<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SignedDuration, D::Error> {
    use serde::de::Error as _;
    let text = String::deserialize(deserializer)?;
    let invalid =
        |why: &dyn fmt::Display| D::Error::custom(format!("invalid interval `{text}`: {why}"));
    let span: Span = text.parse().map_err(|error| invalid(&error))?;
    let every = span
        .to_duration(SpanRelativeTo::days_are_24_hours())
        .map_err(|error| invalid(&error))?;
    if every.is_positive() {
        Ok(every)
    } else {
        Err(invalid(&"not positive"))
    }
}

/// A zone of Compute Engine, `<region>-<letter>`, as `us-central1-a`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Zone(String);

impl Zone {
    /// Returns the zone's region: the zone without its letter.
    #[must_use]
    pub fn region(&self) -> &str {
        self.0
            .rsplit_once('-')
            .map_or(&self.0, |(region, _)| region)
    }
}

impl FromStr for Zone {
    type Err = Error;

    /// Reads `<region>-<letter>`: a region of lower-case words joined by `-`, ending in a digit,
    /// and one lower-case letter.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] for any other text.
    fn from_str(text: &str) -> Result<Zone, Error> {
        let refused = || {
            Error::declared(format!(
                "invalid zone `{text}`: expected `<region>-<letter>`, as `us-central1-a`"
            ))
        };
        let (region, letter) = text.rsplit_once('-').ok_or_else(refused)?;
        let lower = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        };
        let letter = letter.len() == 1 && letter.chars().all(|c| c.is_ascii_lowercase());
        let region = region.contains('-')
            && region.split('-').all(lower)
            && region.ends_with(|c: char| c.is_ascii_digit());
        if letter && region {
            Ok(Zone(text.to_owned()))
        } else {
            Err(refused())
        }
    }
}

impl TryFrom<String> for Zone {
    type Error = Error;

    fn try_from(text: String) -> Result<Zone, Error> {
        text.parse()
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A transport protocol a host serves on.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display, strum::EnumString,
)]
#[strum(serialize_all = "lowercase")]
pub enum Protocol {
    /// TCP.
    Tcp,
    /// UDP.
    Udp,
}

/// A port, or a range of ports, a host serves to the internet on: `<port>[-<port>]/<tcp|udp>`, as
/// `443/tcp` or `60000-61000/udp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Port {
    protocol: Protocol,
    first: u16,
    last: u16,
}

impl Port {
    /// Returns the port `port` of `protocol`.
    #[must_use]
    pub fn new(protocol: Protocol, port: u16) -> Port {
        Port {
            protocol,
            first: port,
            last: port,
        }
    }

    /// Returns its protocol.
    #[must_use]
    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    /// Returns its ports, first to last.
    #[must_use]
    pub fn ports(&self) -> RangeInclusive<u16> {
        self.first..=self.last
    }

    /// Returns its ports as Compute writes them: `<port>` or `<first>-<last>`.
    pub fn range(&self) -> String {
        if self.first == self.last {
            self.first.to_string()
        } else {
            format!("{}-{}", self.first, self.last)
        }
    }
}

impl FromStr for Port {
    type Err = Error;

    /// Reads `<port>[-<port>]/<tcp|udp>`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] for any other text.
    fn from_str(text: &str) -> Result<Port, Error> {
        let refused = || {
            Error::declared(format!(
                "invalid port `{text}`: expected `<port>[-<port>]/<tcp|udp>`, as `443/tcp`"
            ))
        };
        let (ports, protocol) = text.split_once('/').ok_or_else(refused)?;
        let protocol: Protocol = protocol.parse().map_err(|_| refused())?;
        if ports.split('-').any(|port| port.parse() == Ok(0_u16)) {
            return Err(Error::declared(format!(
                "invalid port `{text}`: port 0 is no port a firewall admits"
            )));
        }
        let number = |text: &str| text.parse::<u16>().ok().filter(|port| *port > 0);
        let (first, last) = match ports.split_once('-') {
            Some((first, last)) => (number(first), number(last)),
            None => (number(ports), number(ports)),
        };
        match (first, last) {
            (Some(first), Some(last)) if first <= last => Ok(Port {
                protocol,
                first,
                last,
            }),
            _ => Err(refused()),
        }
    }
}

impl TryFrom<String> for Port {
    type Error = Error;

    fn try_from(text: String) -> Result<Port, Error> {
        text.parse()
    }
}

impl fmt::Display for Port {
    /// Writes `<port>[-<port>]/<protocol>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.range(), self.protocol)
    }
}

/// A machine's architecture, as Compute names it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    strum::Display,
    strum::EnumString,
    serde::Serialize,
)]
pub enum Architecture {
    /// 64-bit ARM.
    #[strum(serialize = "ARM64")]
    #[serde(rename = "ARM64")]
    Arm64,
    /// 64-bit x86.
    #[strum(serialize = "X86_64")]
    #[serde(rename = "X86_64")]
    X86_64,
}

impl From<Platform> for Architecture {
    /// Returns the architecture of `platform`'s processor.
    fn from(platform: Platform) -> Self {
        match platform {
            Platform::Aarch64Linux | Platform::Aarch64Darwin => Architecture::Arm64,
            Platform::X86_64Linux | Platform::X86_64Darwin => Architecture::X86_64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A zone is `<region>-<letter>`; a port is `<port>[-<port>]/<tcp|udp>`.
    #[test]
    fn zones_and_ports_read_as_compute_names_them() {
        let zone: Zone = "northamerica-northeast1-b".parse().expect("a zone");
        assert_eq!(zone.region(), "northamerica-northeast1");
        for invalid in [
            "us-central1",
            "us-central1-ab",
            "central1-a",
            "US-central1-a",
            "-a",
        ] {
            assert!(invalid.parse::<Zone>().is_err(), "{invalid}");
        }
        let range: Port = "60000-61000/udp".parse().expect("a range");
        assert_eq!(range.ports(), 60000..=61000);
        assert_eq!(range.protocol(), Protocol::Udp);
        assert_eq!(range.to_string(), "60000-61000/udp");
        for invalid in ["443", "443/sctp", "0/tcp", "2-1/tcp", "70000/tcp", "a/tcp"] {
            assert!(invalid.parse::<Port>().is_err(), "{invalid}");
        }
    }

    /// Returns the schedule `every` and `keep` state, or why it is refused.
    fn schedule(every: &str, keep: &str) -> Result<Schedule, String> {
        let table = format!("every = \"{every}\"\nkeep = \"{keep}\"");
        toml::from_str(&table).map_err(|error: toml::de::Error| error.message().to_owned())
    }

    // A schedule is hours dividing a day, or a day, and whole days kept; a snapshot is a Compute
    // name; a billing export is `<project>.<dataset>`.
    #[test]
    fn schedules_snapshots_and_exports_read_as_google_takes_them() {
        assert_eq!(schedule("4h", "14d"), Ok(Schedule { hours: 4, days: 14 }));
        assert_eq!(schedule("1d", "1d"), Ok(Schedule { hours: 24, days: 1 }));
        for (every, keep) in [("5h", "14d"), ("24h", "14d"), ("0h", "1d"), ("4h", "2w")] {
            assert!(schedule(every, keep).is_err(), "{every} {keep}");
        }
        assert!("forge-2026-12-01".parse::<SnapshotName>().is_ok());
        for invalid in ["Forge", "1forge", "forge-", &"a".repeat(64)] {
            assert!(invalid.parse::<SnapshotName>().is_err(), "{invalid}");
        }
        let export: Dataset = "acme.example:infra.billing".parse().expect("an export");
        assert_eq!(
            (export.project.as_str(), export.dataset.as_str()),
            ("acme.example:infra", "billing")
        );
        assert!("billing".parse::<Dataset>().is_err());
    }
}
