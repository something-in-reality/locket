//! [`Domain`] and [`Record`]: a DNS name, and a record a zone holds, as a `locket.dns` states it:
//! a host's, or the locket's own.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use protocol::process::SecretName;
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
    #[must_use]
    pub fn within(&self, zone: &str) -> bool {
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

/// The records a `locket.dns` states, by the name each record's name is relative to.
pub type Records = BTreeMap<Domain, Vec<Record>>;

/// A record a zone holds as what uses its name states it: its type, its name relative to the
/// name it is listed under (that name itself when absent), its content, an MX record's priority,
/// and its TTL and proxying where stated.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Stated")]
pub struct Record {
    /// The type.
    pub r#type: Type,
    /// The name, relative to the name the record is listed under.
    pub name: Option<Domain>,
    /// The content.
    pub content: Content,
    /// A mail exchanger's priority.
    pub priority: Option<u16>,
    /// The time to live in seconds; 1 is Cloudflare's automatic, which an unstated TTL takes.
    pub ttl: Option<i64>,
    /// Whether Cloudflare proxies the name; an unstated one is not proxied.
    pub proxied: Option<bool>,
}

/// A record's content: as stated, or a TXT record's DKIM key (RFC 8463) of the Ed25519 signing
/// key the host derives by the name ([`identity::Seed::ed25519_key`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// The content as stated.
    Text(String),
    /// The DKIM key of the signing key of the name.
    Dkim(SecretName),
}

/// Returns the content of a DKIM key record of the Ed25519 public key `public` (RFC 8463).
pub(crate) fn dkim(public: &[u8; 32]) -> String {
    format!("v=DKIM1; k=ed25519; p={}", STANDARD.encode(public))
}

/// A record as `locket.dns` states it, with `content` or `dkim`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    r#type: Type,
    name: Option<Domain>,
    content: Option<String>,
    dkim: Option<SecretName>,
    priority: Option<u16>,
    ttl: Option<i64>,
    proxied: Option<bool>,
}

impl TryFrom<Stated> for Record {
    type Error = String;

    /// Reads a record of `content` or, of a TXT record, `dkim`, with a priority if and only if
    /// it is an MX record.
    fn try_from(stated: Stated) -> Result<Record, String> {
        let content = match (stated.content, stated.dkim) {
            (Some(text), None) => Content::Text(text),
            (None, Some(name)) if stated.r#type == Type::Txt => Content::Dkim(name),
            (None, Some(_)) => return Err(String::from("`dkim` states a TXT record's content")),
            _ => return Err(String::from("a record states one of `content` and `dkim`")),
        };
        match (stated.r#type == Type::Mx, stated.priority) {
            (true, None) => return Err(String::from("an MX record states its `priority`")),
            (false, Some(_)) => return Err(String::from("`priority` is an MX record's")),
            _ => {}
        }
        Ok(Record {
            r#type: stated.r#type,
            name: stated.name,
            content,
            priority: stated.priority,
            ttl: stated.ttl,
            proxied: stated.proxied,
        })
    }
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

    // A record states its content or, a TXT record, the signing key whose DKIM key it holds, and
    // a priority if and only if it is an MX record; the key's record is RFC 8463's, of the raw
    // public key in base64.
    #[test]
    fn a_record_states_its_content_or_its_dkim_key() {
        let read = |value: serde_json::Value| serde_json::from_value::<Record>(value);
        let stated = read(
            serde_json::json!({ "type": "TXT", "name": "mail._domainkey",
            "content": null, "dkim": "dkim", "priority": null }),
        );
        let name = "dkim".parse().expect("a secret's name");
        assert_eq!(stated.expect("a DKIM record").content, Content::Dkim(name));
        for refused in [
            serde_json::json!({ "type": "MX", "dkim": "dkim" }),
            serde_json::json!({ "type": "TXT", "content": "a", "dkim": "dkim" }),
            serde_json::json!({ "type": "TXT" }),
            serde_json::json!({ "type": "MX", "content": "mail.example.com" }),
            serde_json::json!({ "type": "TXT", "content": "a", "priority": 10 }),
        ] {
            assert!(read(refused.clone()).is_err(), "{refused}");
        }
        assert_eq!(
            dkim(&[0; 32]),
            "v=DKIM1; k=ed25519; p=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
        );
    }
}
