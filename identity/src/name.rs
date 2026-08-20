//! The name a level is minted under. One grammar, because one mechanism
//! mints every level: a DNS label — a host's name is its
//! `networking.hostName`, and a cluster's and a host's both travel in the
//! cloud image name, which every store spells as one.

use std::fmt;
use std::str::FromStr;

use anyhow::{Result, bail};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The longest a label may be — RFC 1035's ceiling, which GCE's resource
/// names take verbatim.
const MAX_LEN: usize = 63;

/// A name in the hierarchy: a cluster's, a host's, and whatever level comes
/// next. Parsed, never validated in passing — a value that exists is a label.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name(String);

impl Name {
    /// Returns the name as the label it parsed from.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::Name;
    ///
    /// let name: Name = "dev-3".parse()?;
    /// assert_eq!(name.as_str(), "dev-3");
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Name {
    type Err = anyhow::Error;

    /// Parses a DNS label: a lowercase letter, then lowercase letters, digits
    /// and dashes, ending on a letter or a digit.
    fn from_str(s: &str) -> Result<Self> {
        let label = s.len() <= MAX_LEN
            && s.starts_with(|c: char| c.is_ascii_lowercase())
            && s.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if label {
            Ok(Name(s.to_owned()))
        } else {
            bail!(
                "`{s}` is no name; a name is a DNS label — a lowercase letter, then lowercase \
                 letters, digits and dashes, at most {MAX_LEN} characters"
            );
        }
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `pad`, not `write_str`, so width and alignment flags apply.
        f.pad(&self.0)
    }
}

// `Ord` orders as the inner `str`, so a `BTreeMap<Name, _>` can be indexed by
// `&str` without allocating.
impl std::borrow::Borrow<str> for Name {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl Serialize for Name {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Name {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_a_dns_label() {
        for good in [
            "dev",
            "dev-3",
            "local-server",
            "a",
            "a1",
            &"a".repeat(MAX_LEN),
        ] {
            assert!(good.parse::<Name>().is_ok(), "{good}");
        }
        for bad in [
            "",
            "-dev",
            "dev-",
            "3dev",
            "Dev",
            "dev_3",
            "dev.3",
            &"a".repeat(MAX_LEN + 1),
        ] {
            assert!(bad.parse::<Name>().is_err(), "{bad}");
        }
    }

    /// The name reads back exactly as it was written: it is key material, so
    /// a normalising parse would move every identity under it.
    #[test]
    fn a_name_displays_as_it_parsed() {
        let name: Name = "dev-3".parse().unwrap();
        assert_eq!(name.to_string(), "dev-3");
        assert_eq!(name.as_str(), "dev-3");
    }

    #[test]
    fn a_name_parses_from_json_and_refuses_the_rest() {
        assert_eq!(
            serde_json::from_str::<Name>("\"dev-3\"").unwrap(),
            "dev-3".parse::<Name>().unwrap()
        );
        assert!(serde_json::from_str::<Name>("\"Dev\"").is_err());
        assert_eq!(
            serde_json::to_string(&"dev-3".parse::<Name>().unwrap()).unwrap(),
            "\"dev-3\""
        );
    }
}
