use std::borrow::Cow;

use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::Error;

const MAX_LEN: usize = 63;

const EXPECTED: &str = "a DNS label of lowercase letters, digits and `-`, beginning and ending \
                        with a letter or digit, at most 63 characters";

/// A DNS label of lowercase letters, digits and dashes.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Name(Cow<'static, str>);

const fn is_label(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (Some(&first), Some(&last)) = (bytes.first(), bytes.last()) else {
        return false;
    };
    if bytes.len() > MAX_LEN || !alphanumeric(first) || !alphanumeric(last) {
        return false;
    }
    let mut at = 0;
    while at < bytes.len() {
        if !alphanumeric(bytes[at]) && bytes[at] != b'-' {
            return false;
        }
        at += 1;
    }
    true
}

const fn alphanumeric(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit()
}

crate::text!(Name, is_label, "a name is a DNS label", Error, |found| {
    Error::Value {
        expected: EXPECTED,
        found,
        source: None,
    }
});

#[cfg(feature = "test-utils")]
impl proptest::arbitrary::Arbitrary for Name {
    type Parameters = ();
    type Strategy = proptest::strategy::BoxedStrategy<Name>;

    fn arbitrary_with(_: Self::Parameters) -> Self::Strategy {
        use proptest::strategy::Strategy as _;

        "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?"
            .prop_map(|text| {
                text.parse::<Name>()
                    .expect("the grammar generates DNS labels")
            })
            .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::Name;

    #[test]
    fn a_name_is_a_dns_label_however_it_is_read() {
        let (longest, long) = ("a".repeat(63), "a".repeat(64));
        let read = |text: &str| {
            let encoded = postcard::to_allocvec(text).expect("text encodes");
            let decoded = postcard::from_bytes::<Name>(&encoded).ok();
            assert_eq!(decoded, text.parse().ok());
            decoded
        };
        for label in ["server-3", "012", "a", "x-1-y", &longest] {
            assert_eq!(read(label).expect("a DNS label").as_str(), label);
        }
        for refused in [
            "", "-dev", "dev-", "Dev", "dev_3", "dev.3", "d\u{e9}v", &long,
        ] {
            assert_eq!(read(refused), None, "{refused}");
        }
    }
}
