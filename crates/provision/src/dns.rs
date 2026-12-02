//! [`Domain`] and [`Record`]: a DNS name, and a record a host requires a zone to hold, as a host's
//! `locket.dns` states it.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use serde::Deserialize;

pub use crate::cloudflare::Type;

/// A DNS name: labels joined by dots, held as Cloudflare holds a name, in Punycode and lower
/// case, without a trailing dot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Domain(String);

impl Domain {
    /// Returns the name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns whether the name is `zone` or below it.
    pub(crate) fn within(&self, zone: &str) -> bool {
        self.0 == zone
            || self
                .0
                .strip_suffix(zone)
                .is_some_and(|label| label.ends_with('.'))
    }

    /// Returns `relative` below the name, or the name itself without one.
    pub(crate) fn join(&self, relative: Option<&Domain>) -> Domain {
        match relative {
            Some(relative) => Domain(format!("{relative}.{self}")),
            None => self.clone(),
        }
    }
}

impl FromStr for Domain {
    type Err = String;

    /// Reads labels joined by dots, each in Unicode or of ASCII letters, digits, `-` and `_`, at
    /// most 63 bytes in Punycode, without a trailing dot.
    fn from_str(text: &str) -> Result<Domain, String> {
        let refused = || format!("invalid DNS name `{text}`: expected labels joined by dots");
        let ascii = idna::domain_to_ascii_cow(text.as_bytes(), idna::AsciiDenyList::EMPTY)
            .map(Cow::into_owned)
            .map_err(|_| refused())?;
        let label = |label: &str| {
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        if ascii.split('.').all(label) {
            Ok(Domain(ascii))
        } else {
            Err(refused())
        }
    }
}

impl TryFrom<String> for Domain {
    type Error = String;

    fn try_from(text: String) -> Result<Domain, String> {
        text.parse()
    }
}

impl fmt::Display for Domain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A record a host requires a zone to hold: its type, its name relative to the name it is listed
/// under (that name itself when absent), its content, and an MX record's priority.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The type.
    pub r#type: Type,
    /// The name, relative to the name the record is listed under.
    pub name: Option<Domain>,
    /// The content.
    pub content: String,
    /// A mail exchanger's priority.
    pub priority: Option<u16>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // A name reads in Punycode and lower case; an empty label, a trailing dot and an invalid
    // label are refused. A name is within itself and the zones above it, not a sibling's.
    #[test]
    fn a_domain_is_labels_in_punycode() {
        let name: Domain = "Mail.Bücher.example".parse().expect("a name");
        assert_eq!(name.as_str(), "mail.xn--bcher-kva.example");
        for refused in ["", "example.com.", "a..b", "a b.com"] {
            assert!(refused.parse::<Domain>().is_err(), "{refused}");
        }
        let zone: Domain = "example.com".parse().expect("a name");
        let mail = zone.join(Some(&"mail".parse().expect("a label")));
        assert_eq!(mail.as_str(), "mail.example.com");
        assert!(mail.within("example.com") && zone.within("example.com"));
        assert!(!mail.within("ail.example.com") && !zone.within("mail.example.com"));
    }
}
