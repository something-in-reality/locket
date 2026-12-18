//! [`Hostname`], a DNS name that a locket serves or publishes records for.

use std::borrow::Cow;

use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::ParseError;

/// The maximum length of a hostname, in bytes: the 255 octets that RFC 1035 allows for a name on
/// the wire, minus its length octets.
const MAX_LEN: usize = 253;

/// The maximum length of a label, as specified by RFC 1035.
const MAX_LABEL: usize = 63;

/// A domain name, written without its trailing dot: labels of lowercase letters, digits, `-` and
/// `_`, each of 1 to 63 bytes, not beginning or ending with `-`, joined by `.`, at most 253 bytes.
///
/// `_` allows the service labels used to name records (RFC 8552), such as `_dmarc.example.org`. A
/// hostname is lowercase because names compare case-insensitively. It is written and read as its
/// text, and is encoded in postcard as a string. Deserializing parses the text.
///
/// # Examples
///
/// ```
/// use schema::Hostname;
///
/// const SITE: Hostname = Hostname::from_static("example.org");
/// assert_eq!("example.org".parse::<Hostname>()?, SITE);
/// assert!("_dmarc.example.org".parse::<Hostname>().is_ok());
/// for refused in ["", "Example.org", "example.org.", "-a.org", "a..org", "a b.org"] {
///     assert!(refused.parse::<Hostname>().is_err(), "{refused}");
/// }
/// # Ok::<(), schema::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Hostname(Cow<'static, str>);

/// Returns whether `bytes` are a hostname.
const fn is_hostname(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_LEN {
        return false;
    }
    let (mut start, mut at) = (0, 0);
    while at <= bytes.len() {
        if at == bytes.len() || bytes[at] == b'.' {
            if !is_label(bytes, start, at) {
                return false;
            }
            start = at + 1;
        } else if !(bytes[at].is_ascii_lowercase()
            || bytes[at].is_ascii_digit()
            || bytes[at] == b'-'
            || bytes[at] == b'_')
        {
            return false;
        }
        at += 1;
    }
    true
}

/// Returns whether `bytes[start..end]` is a label: 1 to 63 bytes, not beginning or ending with
/// `-`.
const fn is_label(bytes: &[u8], start: usize, end: usize) -> bool {
    end > start && end - start <= MAX_LABEL && bytes[start] != b'-' && bytes[end - 1] != b'-'
}

#[cfg(any(test, feature = "test-utils"))]
impl proptest::arbitrary::Arbitrary for Hostname {
    type Parameters = ();
    type Strategy = proptest::strategy::BoxedStrategy<Hostname>;

    /// Returns a strategy of hostnames: one to four DNS labels.
    fn arbitrary_with(_: Self::Parameters) -> Self::Strategy {
        use proptest::strategy::Strategy as _;

        "[a-z0-9]([a-z0-9-]{0,10}[a-z0-9])?(\\.[a-z0-9]([a-z0-9-]{0,10}[a-z0-9])?){0,3}"
            .prop_map(|text| {
                text.parse::<Hostname>()
                    .expect("the grammar generates hostnames")
            })
            .boxed()
    }
}

identity::text!(
    Hostname,
    is_hostname,
    "a hostname is a domain name",
    ParseError,
    |text| ParseError::new("hostname", text)
);
