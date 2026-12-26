use std::str::FromStr;

use derive_more::Display;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::Key;

/// An error that is returned if a text is not a value of the expected type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid `{found}`: expected {expected}")]
pub struct ParseError {
    pub(crate) expected: &'static str,
    pub(crate) found: String,
}

/// Defines a type whose values are the texts for which `$valid` returns true.
macro_rules! text {
    ($(#[$doc:meta])* $name:ident, $valid:path, $expected:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[derive(Display, SerializeDisplay, DeserializeFromStr)]
        pub struct $name(String);

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = ParseError;

            fn from_str(text: &str) -> Result<$name, ParseError> {
                let found = text.to_owned();
                if $valid(text) {
                    Ok($name(found))
                } else {
                    Err(ParseError { expected: $expected, found })
                }
            }
        }
    };
}

text!(
    /// The name of a host: a DNS label of lowercase letters, digits and `-`.
    HostName,
    is_label,
    "a DNS label in lowercase"
);
text!(
    /// The name of a locket: a DNS label of lowercase letters, digits and `-`.
    LocketName,
    is_label,
    "a DNS label in lowercase"
);
text!(
    /// The name of an app: a DNS label of lowercase letters, digits and `-`.
    AppName,
    is_label,
    "a DNS label in lowercase"
);
text!(
    /// The absolute path of a store object, `/nix/store/<hash>-<name>`.
    StorePath,
    is_store_path,
    "`/nix/store/<hash>-<name>`"
);

text!(
    /// The keys that a reader requests: a single key, or every key that starts with a text.
    ///
    /// Such a text is empty or ends with `/`. `deployment` is therefore the key `deployment` alone.
    Prefix,
    is_prefix,
    "a key, or a text that is empty or ends with `/`"
);

impl Prefix {
    /// Returns whether the reader requests `key`.
    #[must_use]
    pub fn contains(&self, key: &Key) -> bool {
        let (key, prefix) = (key.to_string(), self.as_ref());
        key == prefix || (prefix.is_empty() || prefix.ends_with('/')) && key.starts_with(prefix)
    }
}

fn is_prefix(text: &str) -> bool {
    text.is_empty() || text.ends_with('/') || text.parse::<Key>().is_ok()
}

fn is_label(text: &str) -> bool {
    let allowed = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    (1..=63).contains(&text.len())
        && text.bytes().all(allowed)
        && !text.starts_with('-')
        && !text.ends_with('-')
}

fn is_store_path(text: &str) -> bool {
    let object = text.strip_prefix("/nix/store/");
    let Some((hash, name)) = object.and_then(|object| object.split_once('-')) else {
        return false;
    };
    let base32 = |byte: u8| b"0123456789abcdfghijklmnpqrsvwxyz".contains(&byte);
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"+-._?=".contains(&byte);
    hash.len() == 32
        && hash.bytes().all(base32)
        && !name.is_empty()
        && !name.starts_with('.')
        && name.bytes().all(allowed)
}
