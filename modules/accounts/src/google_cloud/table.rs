//! The grammar of a table under the kind `google-cloud`: a host's `machine` ([`Machine`]) and the
//! locket's `bucket` ([`Store`]), with the names Compute Engine takes in them ([`Zone`],
//! [`MachineType`], [`Schedule`], [`SnapshotName`]) and what a host's system states of its
//! instance ([`Architecture`], [`Port`]).

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use bytesize::ByteSize;
use nix::Platform;
use serde::{Deserialize, Deserializer};

/// The longest name Compute Engine and Cloud Storage take.
pub(crate) const LONGEST: usize = 63;

/// A value a table states that its grammar refuses: what it should be, and the value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {what} `{value}`: expected {expected}")]
pub struct Invalid {
    /// What the value is of.
    pub what: &'static str,
    /// What it should be.
    pub expected: &'static str,
    /// The value.
    pub value: String,
}

/// A host's machine of kind `google-cloud`: a Compute Engine instance in `project`, an account
/// `accounts/google-cloud/<project>.toml` declares, in `zone`, of `machine-type`, its boot `disk`
/// in whole GiB, and optionally its disk's `snapshots = { every, keep }` and the snapshot a new
/// instance's disk is restored from, `restore`.
///
/// # Examples
///
/// ```
/// use accounts::google_cloud::Machine;
///
/// let machine: Machine = toml::from_str(r#"
///     project = "acme-infra"
///     zone = "us-central1-a"
///     machine-type = "c4a-standard-4"
///     disk = "100GiB"
///     snapshots = { every = "4h", keep = "14d" }
/// "#)?;
/// assert_eq!(machine.disk, 100);
/// assert_eq!(machine.zone.region(), "us-central1");
/// # Ok::<(), toml::de::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Machine {
    /// The project, an account of `accounts/google-cloud/`.
    pub project: String,
    /// The instance's zone.
    pub zone: Zone,
    /// The instance's machine type.
    pub machine_type: MachineType,
    /// The boot disk's size, in GiB.
    #[serde(deserialize_with = "whole_gib")]
    pub disk: u64,
    /// The boot disk's snapshot schedule; none when it is not snapshotted.
    pub snapshots: Option<Schedule>,
    /// The snapshot a new instance's boot disk is made from; none for the host's image.
    pub restore: Option<SnapshotName>,
}

/// The locket's bucket of kind `google-cloud`, `[locket] bucket = { google-cloud = { project } }`:
/// the Cloud Storage bucket `<project>-<locket>` in `project`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Store {
    /// The project, an account of `accounts/google-cloud/`.
    pub project: String,
}

/// A GiB, the unit Compute Engine sizes a disk in.
const GIB: u64 = 1 << 30;

/// Reads a size that is a whole number of GiB, as that number.
fn whole_gib<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    use serde::de::Error as _;
    let size = ByteSize::deserialize(deserializer)?;
    if size.as_u64() % GIB == 0 && size.as_u64() > 0 {
        Ok(size.as_u64() / GIB)
    } else {
        Err(D::Error::custom(Invalid {
            what: "disk",
            expected: "a whole number of GiB, as `50GiB`",
            value: size.to_string(),
        }))
    }
}

/// A Compute Engine zone, `<region>-<letter>`, as `us-central1-a`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Zone(String);

impl Zone {
    /// Returns the zone's region, as `us-central1`.
    #[must_use]
    pub fn region(&self) -> &str {
        self.0
            .rsplit_once('-')
            .map_or(&self.0, |(region, _)| region)
    }
}

impl FromStr for Zone {
    type Err = Invalid;

    fn from_str(text: &str) -> Result<Zone, Invalid> {
        let refused = || Invalid {
            what: "zone",
            expected: "`<region>-<letter>`, as `us-central1-a`",
            value: text.to_owned(),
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
    type Error = Invalid;

    fn try_from(text: String) -> Result<Zone, Invalid> {
        text.parse()
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A Compute Engine machine type: lower-case letters, digits and `-`, as `c4a-standard-4`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct MachineType(String);

impl MachineType {
    /// Returns the machine type.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for MachineType {
    type Err = Invalid;

    fn from_str(text: &str) -> Result<MachineType, Invalid> {
        let valid = !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if valid {
            Ok(MachineType(text.to_owned()))
        } else {
            Err(Invalid {
                what: "machine type",
                expected: "lower-case letters, digits and `-`, as `c4a-standard-4`",
                value: text.to_owned(),
            })
        }
    }
}

impl TryFrom<String> for MachineType {
    type Error = Invalid;

    fn try_from(text: String) -> Result<MachineType, Invalid> {
        text.parse()
    }
}

impl fmt::Display for MachineType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The hours in a day, the cycle of a daily schedule.
const DAY: u32 = 24;

/// A boot disk's snapshot schedule: snapshotted every `hours` from midnight UTC, a divisor of a
/// day, each snapshot kept `days`.
///
/// A table states it as `snapshots = { every, keep }`: `every` is `1h` to `12h` dividing a day,
/// or `1d`; `keep` is whole days, as `14d`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Stated")]
pub struct Schedule {
    /// The hours between snapshots.
    pub hours: u32,
    /// The days each snapshot is kept.
    pub days: u32,
}

/// A schedule as a table states it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    every: String,
    keep: String,
}

impl TryFrom<Stated> for Schedule {
    type Error = Invalid;

    fn try_from(Stated { every, keep }: Stated) -> Result<Schedule, Invalid> {
        let hours = match every.strip_suffix('h').map(str::parse::<u32>) {
            Some(Ok(hours)) if hours > 0 && hours < DAY && DAY.is_multiple_of(hours) => hours,
            _ if every == "1d" => DAY,
            _ => {
                return Err(Invalid {
                    what: "snapshot interval",
                    expected: "`1h` to `12h` dividing a day, or `1d`",
                    value: every,
                });
            }
        };
        let days = match keep.strip_suffix('d').map(str::parse::<u32>) {
            Some(Ok(days)) if days > 0 => days,
            _ => {
                return Err(Invalid {
                    what: "snapshot retention",
                    expected: "whole days, as `14d`",
                    value: keep,
                });
            }
        };
        Ok(Schedule { hours, days })
    }
}

/// The name of a snapshot, as Compute Engine names one: a lower-case letter, then lower-case
/// letters, digits and `-`, ending in no `-`, at most [`LONGEST`] characters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct SnapshotName(String);

impl FromStr for SnapshotName {
    type Err = Invalid;

    fn from_str(text: &str) -> Result<SnapshotName, Invalid> {
        let valid = text.len() <= LONGEST
            && text.starts_with(|c: char| c.is_ascii_lowercase())
            && !text.ends_with('-')
            && text
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if valid {
            Ok(SnapshotName(text.to_owned()))
        } else {
            Err(Invalid {
                what: "snapshot",
                expected: "a Compute Engine name, a lower-case letter then lower-case letters, \
                           digits and `-`",
                value: text.to_owned(),
            })
        }
    }
}

impl TryFrom<String> for SnapshotName {
    type Error = Invalid;

    fn try_from(text: String) -> Result<SnapshotName, Invalid> {
        text.parse()
    }
}

impl fmt::Display for SnapshotName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An instance's architecture, as Compute Engine names it.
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
    fn from(platform: Platform) -> Self {
        match platform {
            Platform::Aarch64Linux | Platform::Aarch64Darwin => Architecture::Arm64,
            Platform::X86_64Linux | Platform::X86_64Darwin => Architecture::X86_64,
        }
    }
}

/// A firewall's protocol.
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

/// Ports of one protocol a firewall rule admits: a range, a single port the range of itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Port {
    /// The protocol.
    pub protocol: Protocol,
    /// The ports.
    pub ports: RangeInclusive<u16>,
}

impl Port {
    /// Returns every port of `ports`, TCP's then UDP's.
    pub(crate) fn of(ports: &provider::Ports) -> Vec<Port> {
        let tcp = ports.tcp.iter().map(|ports| (Protocol::Tcp, ports));
        let udp = ports.udp.iter().map(|ports| (Protocol::Udp, ports));
        tcp.chain(udp)
            .map(|(protocol, ports)| Port {
                protocol,
                ports: ports.clone(),
            })
            .collect()
    }

    /// Returns the range as a firewall rule writes it: `443`, or `60000-61000`.
    #[must_use]
    pub fn range(&self) -> String {
        let (first, last) = (self.ports.start(), self.ports.end());
        if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        }
    }
}

impl fmt::Display for Port {
    /// Writes `<range>/<protocol>`, as `443/tcp`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.range(), self.protocol)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(table: &str) -> Result<Machine, String> {
        toml::from_str(table).map_err(|error: toml::de::Error| error.message().to_owned())
    }

    // A zone is `<region>-<letter>`; a disk whole GiB; a schedule hours dividing a day, or a day,
    // and whole days kept; a snapshot a Compute name; and nothing else is read.
    #[test]
    fn a_machine_reads_as_compute_engine_takes_it() {
        let read = machine(
            "project = \"acme\"\nzone = \"northamerica-northeast1-b\"\n\
             machine-type = \"c4a-standard-1\"\ndisk = \"50GiB\"\n\
             snapshots = { every = \"4h\", keep = \"14d\" }\nrestore = \"forge-2026-12-01\"",
        )
        .expect("a machine");
        assert_eq!(read.zone.region(), "northamerica-northeast1");
        assert_eq!(read.snapshots, Some(Schedule { hours: 4, days: 14 }));
        for invalid in [
            "us-central1",
            "us-central1-ab",
            "central1-a",
            "US-central1-a",
            "-a",
        ] {
            assert!(invalid.parse::<Zone>().is_err(), "{invalid}");
        }
        for (every, keep) in [("5h", "14d"), ("24h", "14d"), ("0h", "1d"), ("4h", "2w")] {
            let table = format!(
                "project = \"a\"\nzone = \"us-central1-a\"\nmachine-type = \"e2-micro\"\n\
                 disk = \"10GiB\"\nsnapshots = {{ every = \"{every}\", keep = \"{keep}\" }}"
            );
            assert!(machine(&table).is_err(), "{every} {keep}");
        }
        for invalid in ["Forge", "1forge", "forge-", &"a".repeat(64)] {
            assert!(invalid.parse::<SnapshotName>().is_err(), "{invalid}");
        }
        let half = "project = \"a\"\nzone = \"us-central1-a\"\nmachine-type = \"e2-micro\"\n\
                    disk = \"10.5GiB\"";
        assert!(machine(half).is_err());
        let unknown = "project = \"a\"\nzone = \"us-central1-a\"\nmachine-type = \"e2-micro\"\n\
                       disk = \"10GiB\"\nregion = \"us\"";
        assert!(machine(unknown).is_err());
    }

    // Each port of a host's firewall is a range of one protocol.
    #[test]
    fn ports_are_ranges_of_a_protocol() {
        let ports = provider::Ports {
            tcp: vec![25..=25, 443..=443],
            udp: vec![60000..=61000, 62000..=62000],
        };
        let written: Vec<String> = Port::of(&ports).iter().map(ToString::to_string).collect();
        assert_eq!(
            written,
            ["25/tcp", "443/tcp", "60000-61000/udp", "62000/udp"]
        );
    }
}
