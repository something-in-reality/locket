//! A DNS record as a host's modules declare it for a hostname.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::ParseError;

/// A record of a hostname: its type, and its data.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Schema)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The record's type.
    #[serde(rename = "type")]
    pub kind: Kind,
    /// The record's data, in the presentation format of its type, such as `10 mail.example.org`.
    pub value: String,
}

/// The type of a record.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
#[serde(rename_all = "UPPERCASE")]
pub enum Kind {
    /// An IPv4 address.
    A,
    /// An IPv6 address.
    Aaaa,
    /// The name that this one is an alias of.
    Cname,
    /// A mail server, after its preference.
    Mx,
    /// Text.
    Txt,
}

impl Kind {
    /// Every type.
    pub const ALL: [Kind; 5] = [Kind::A, Kind::Aaaa, Kind::Cname, Kind::Mx, Kind::Txt];

    /// Returns the type's name in DNS, such as `AAAA`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Kind::A => "A",
            Kind::Aaaa => "AAAA",
            Kind::Cname => "CNAME",
            Kind::Mx => "MX",
            Kind::Txt => "TXT",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Kind {
    type Err = ParseError;

    /// Parses the name of a type, as [`Kind::as_str`] returns it.
    fn from_str(text: &str) -> Result<Kind, ParseError> {
        let kind = Kind::ALL.into_iter().find(|kind| kind.as_str() == text);
        kind.ok_or_else(|| ParseError::new("record type", text))
    }
}

#[cfg(test)]
mod tests {
    use super::Kind;

    #[test]
    fn a_type_is_parsed_from_its_name_in_dns() {
        for kind in Kind::ALL {
            let parsed: Kind = kind.as_str().parse().expect("a type");
            assert_eq!(parsed, kind);
        }
    }
}
