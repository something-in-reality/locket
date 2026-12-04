//! [`Requirements`]: what a host, or the locket beside its hosts, needs from outside the locket.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use identity::Name;
use jiff::SignedDuration;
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
/// assert!("_dmarc.example.com".parse::<DomainName>().is_ok());
/// for malformed in ["a..b", "a b.example", "a@b.example", "a/b.example"] {
///     assert!(malformed.parse::<DomainName>().is_err(), "{malformed}");
/// }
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
        let labels = ascii.split('.').all(|label| {
            let characters = label.bytes();
            (1..=63).contains(&label.len())
                && characters
                    .into_iter()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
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
/// record's value is `10 mail.example.com`, a `TXT` record's its text; or the public key of a
/// host's signing key, as a DKIM record publishes it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The record's owner name.
    pub name: DomainName,
    /// Its type.
    #[serde(rename = "type")]
    pub kind: RecordType,
    /// Its data.
    pub value: Value,
}

/// A [`Record`]'s data: its text, or the public key of the signing key the host derives by a
/// name, a service's `ed25519` secret, whose key [`Host::public_keys`](crate::Host) holds.
///
/// In JSON, the text, or `{ "public-key": "<name>" }`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    /// The data in the type's presentation format.
    Text(String),
    /// The public key of the host's `ed25519` secret of this name.
    PublicKey {
        /// The secret's name.
        #[serde(rename = "public-key")]
        public_key: String,
    },
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Text(text) => f.write_str(text),
            Value::PublicKey { public_key } => write!(f, "public key of `{public_key}`"),
        }
    }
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

/// The ports a host's firewall admits from anywhere, as `networking.firewall` states them: each
/// an inclusive range, `{ "start": 6000, "end": 6010 }`, a single port the range of itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ports {
    /// TCP ports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tcp: Vec<RangeInclusive<u16>>,
    /// UDP ports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub udp: Vec<RangeInclusive<u16>>,
}

impl Ports {
    /// Returns whether no port is admitted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tcp.is_empty() && self.udp.is_empty()
    }
}

/// Object storage a host's services write.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    /// The systemd services that write it, each given the identity the provider grants it to.
    pub services: Vec<String>,
    /// How often its services write a snapshot to it, which a provider notes a bucket late
    /// against; none for a bucket of no schedule.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "interval")]
    pub every: Option<SignedDuration>,
}

/// A bucket's interval as JSON holds it: a positive span in jiff's friendly format, days of 24
/// hours, as `1d`.
mod interval {
    use jiff::{SignedDuration, Span, SpanRelativeTo};
    use serde::{Deserialize as _, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        every: &Option<SignedDuration>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match every {
            Some(every) => serializer.collect_str(&format_args!("{every:#}")),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<SignedDuration>, D::Error> {
        use serde::de::Error as _;
        let Some(text) = Option::<String>::deserialize(deserializer)? else {
            return Ok(None);
        };
        let invalid = |why: &dyn std::fmt::Display| {
            D::Error::custom(format!("invalid interval `{text}`: {why}"))
        };
        let span: Span = text.parse().map_err(|error| invalid(&error))?;
        let every = span
            .to_duration(SpanRelativeTo::days_are_24_hours())
            .map_err(|error| invalid(&error))?;
        match every.is_positive() {
            true => Ok(Some(every)),
            false => Err(invalid(&"not positive")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Bucket;

    // A bucket's interval reads jiff's friendly format, days as 24 hours, writes back as it reads,
    // and is refused unless positive.
    #[test]
    fn a_buckets_interval_reads_and_writes_back() {
        let read = |every: &str| {
            serde_json::from_value::<Bucket>(
                serde_json::json!({ "services": ["restic"], "every": every }),
            )
        };
        let daily = read("1d").expect("an interval");
        assert_eq!(daily.every.map(|every| every.as_secs()), Some(86_400));
        let written = serde_json::to_value(&daily).expect("written");
        assert_eq!(written["every"], "24h");
        assert_eq!(
            serde_json::from_value::<Bucket>(written)
                .expect("read back")
                .every,
            daily.every
        );
        for refused in ["0s", "daily"] {
            assert!(read(refused).expect_err(refused).is_data(), "{refused}");
        }
        let none = serde_json::from_value::<Bucket>(serde_json::json!({ "services": ["restic"] }));
        assert_eq!(none.expect("no interval").every, None);
    }
}
