use std::borrow::Cow;

use identity::RelayUrl;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::ParseError;

/// The 255 octets that RFC 1035 allows on the wire, without its length octets.
const MAX_LEN: usize = 253;

const MAX_LABEL: usize = 63;

/// A domain name in lowercase, without its trailing dot; a label may have `_`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Hostname(Cow<'static, str>);

impl Hostname {
    /// Returns the URL of the relay that is served at the hostname.
    #[must_use]
    pub fn relay(&self) -> RelayUrl {
        let url = format!("https://{self}/").parse();
        url.expect("a hostname is a URL's host")
    }
}

const fn is_hostname(text: &str) -> bool {
    let bytes = text.as_bytes();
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

const fn is_label(bytes: &[u8], start: usize, end: usize) -> bool {
    end > start && end - start <= MAX_LABEL && bytes[start] != b'-' && bytes[end - 1] != b'-'
}

#[cfg(any(test, feature = "test-utils"))]
impl proptest::arbitrary::Arbitrary for Hostname {
    type Parameters = ();
    type Strategy = proptest::strategy::BoxedStrategy<Hostname>;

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
