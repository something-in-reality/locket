//! [`Requirements`]: what a host, or the locket beside its hosts, needs from outside the locket.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use identity::Name;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::{Error, Result};

/// What a host, or the locket beside its hosts, needs from outside the locket.
///
/// Evaluation writes it as JSON into each host's `configuration.json` from `locket.requires` and
/// `networking.firewall`; every field is absent when empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Requirements {
    /// The names that resolve to the host's addresses.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub names: BTreeSet<DomainName>,
    /// The DNS records it needs beside those.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub records: Vec<Record>,
    /// The ports its firewall admits from anywhere.
    #[serde(default, skip_serializing_if = "Ports::is_empty")]
    pub ports: Ports,
    /// The object storage its services write, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub buckets: BTreeMap<Name, Bucket>,
}

impl Requirements {
    /// Returns whether nothing is required.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Requirements::default()
    }
}

/// A DNS name in its A-label form: lowercase ASCII, each label at most 63 bytes, at most 253 in
/// all, with no trailing dot.
///
/// Parsing maps a U-label to its A-label through UTS #46, so `bücher.example` is
/// `xn--bcher-kva.example`. A label may hold `_`, as `_dmarc` does.
///
/// # Examples
///
/// ```
/// use provider::DomainName;
///
/// let name: DomainName = "Mail.Example.com.".parse()?;
/// assert_eq!(name.to_string(), "mail.example.com");
/// assert!(name.is_within(&"example.com".parse()?));
/// assert!("a..b".parse::<DomainName>().is_err());
/// # Ok::<(), provider::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct DomainName(String);

impl DomainName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns whether the name is `zone` or a name beneath it.
    #[must_use]
    pub fn is_within(&self, zone: &DomainName) -> bool {
        self.0 == zone.0
            || self
                .0
                .strip_suffix(&zone.0)
                .is_some_and(|rest| rest.ends_with('.'))
    }
}

impl FromStr for DomainName {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let invalid = |source| Error::DomainName {
            name: text.to_owned(),
            source,
        };
        let trimmed = text.strip_suffix('.').unwrap_or(text);
        let ascii = idna::domain_to_ascii(trimmed).map_err(|error| invalid(Some(error)))?;
        let labels = ascii
            .split('.')
            .all(|label| (1..=63).contains(&label.len()));
        if ascii.len() <= 253 && labels {
            Ok(DomainName(ascii))
        } else {
            Err(invalid(None))
        }
    }
}

impl fmt::Display for DomainName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A DNS record, its value in the type's presentation format (RFC 1035 section 5.1): an `MX`
/// record's value is `10 mail.example.com`, a `TXT` record's its text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The record's owner name.
    pub name: DomainName,
    /// Its type.
    #[serde(rename = "type")]
    pub kind: RecordType,
    /// Its data.
    pub value: String,
}

impl fmt::Display for Record {
    /// Writes the record as a zone file line holds it, without class or TTL.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.name, self.kind, self.value)
    }
}

/// The type of a [`Record`].
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE")]
pub enum RecordType {
    /// An IPv4 address.
    A,
    /// An IPv6 address.
    Aaaa,
    /// An alias.
    Cname,
    /// A mail exchanger.
    Mx,
    /// Text.
    Txt,
    /// A service's location.
    Srv,
    /// The certificate authorities that may issue for the name.
    Caa,
}

/// The ports a host's firewall admits from anywhere, as `networking.firewall` states them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ports {
    /// TCP ports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tcp: Vec<PortRange>,
    /// UDP ports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub udp: Vec<PortRange>,
}

impl Ports {
    /// Returns whether no port is admitted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tcp.is_empty() && self.udp.is_empty()
    }
}

/// An inclusive range of ports, `from` to `to`, as `allowedTCPPortRanges` holds one; a single
/// port is the range of itself.
///
/// # Examples
///
/// ```
/// use provider::PortRange;
///
/// let range: PortRange = "6000-6010".parse()?;
/// assert_eq!((range.from(), range.to()), (6000, 6010));
/// assert_eq!("25".parse::<PortRange>()?.to_string(), "25");
/// assert!("10-1".parse::<PortRange>().is_err());
/// # Ok::<(), provider::Error>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "Bounds", into = "Bounds")]
pub struct PortRange {
    from: u16,
    to: u16,
}

/// A [`PortRange`]'s fields as JSON holds them.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bounds {
    from: u16,
    to: u16,
}

impl PortRange {
    /// Returns the range from `from` to `to`.
    ///
    /// # Errors
    ///
    /// [`Error::PortRange`] if `from` is greater than `to`.
    pub fn new(from: u16, to: u16) -> Result<Self> {
        if from <= to {
            Ok(PortRange { from, to })
        } else {
            Err(Error::PortRange {
                range: format!("{from}-{to}"),
            })
        }
    }

    /// Returns the first port.
    #[must_use]
    pub fn from(&self) -> u16 {
        self.from
    }

    /// Returns the last port.
    #[must_use]
    pub fn to(&self) -> u16 {
        self.to
    }
}

impl From<u16> for PortRange {
    fn from(port: u16) -> Self {
        PortRange { from: port, to: port }
    }
}

impl TryFrom<Bounds> for PortRange {
    type Error = Error;

    fn try_from(bounds: Bounds) -> Result<Self> {
        PortRange::new(bounds.from, bounds.to)
    }
}

impl From<PortRange> for Bounds {
    fn from(range: PortRange) -> Self {
        Bounds {
            from: range.from,
            to: range.to,
        }
    }
}

impl FromStr for PortRange {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let invalid = || Error::PortRange {
            range: text.to_owned(),
        };
        let (from, to) = text.split_once('-').unwrap_or((text, text));
        let from = from.parse().map_err(|_| invalid())?;
        let to = to.parse().map_err(|_| invalid())?;
        PortRange::new(from, to).map_err(|_| invalid())
    }
}

impl fmt::Display for PortRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.from == self.to {
            write!(f, "{}", self.from)
        } else {
            write!(f, "{}-{}", self.from, self.to)
        }
    }
}

/// Object storage a host's service writes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    /// The systemd service that writes it, whose identity the provider grants it to.
    pub service: String,
}
