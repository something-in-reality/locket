//! [`Zone`], [`Port`], [`Protocol`] and [`Architecture`]: what a cloud host's `system` and its
//! firewall state of a Google Cloud instance, and the bucket that backs a locket's store.

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use serde::Deserialize;

use crate::error::Error;

/// Returns the bucket that backs the blob store of the store hosts of `locket` in `project`:
/// `<project>-<locket>`.
#[must_use]
pub fn bucket(project: &str, locket: &str) -> String {
    format!("{project}-{locket}")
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
}
