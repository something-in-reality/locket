//! The git revision: one spelling of an object id for everything the lock
//! pins, everything the builder polls and every record that names one.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The characters an object id is written in.
///
/// The full id, because an abbreviation names a different commit as a
/// repository grows.
const LEN: usize = 40;

/// A git object id: forty lowercase hex characters as `git rev-parse` prints
/// one, the twenty bytes themselves once parsed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Rev([u8; LEN / 2]);

impl Rev {
    /// Returns the object id itself.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; LEN / 2] {
        &self.0
    }
}

impl FromStr for Rev {
    type Err = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the text is not forty lowercase hex characters.
    fn from_str(text: &str) -> Result<Self> {
        let mut bytes = [0u8; LEN / 2];
        let lowercase = !text.bytes().any(|b| b.is_ascii_uppercase());
        if !lowercase || hex::decode_to_slice(text, &mut bytes).is_err() {
            return Err(Error::Value {
                expected: "forty lowercase hex characters",
                found: text.to_owned(),
            });
        }
        Ok(Rev(bytes))
    }
}

impl TryFrom<String> for Rev {
    type Error = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the text is not forty lowercase hex characters.
    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<Rev> for String {
    fn from(rev: Rev) -> String {
        rev.to_string()
    }
}

impl fmt::Display for Rev {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `pad`, not `write_str`, so width and alignment flags apply.
        f.pad(&hex::encode(self.0))
    }
}

impl fmt::Debug for Rev {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Rev").field(&self.to_string()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_is_forty_lowercase_hex_characters() {
        let rev = "e4bae1bd10c9c57b2cf517953ab70060a828ee6f";
        let parsed: Rev = rev.parse().unwrap();
        assert_eq!(parsed.to_string(), rev);
        assert_eq!(hex::encode(parsed.as_bytes()), rev);
        for bad in [
            "e4bae1bd",
            &rev.to_uppercase(),
            &format!("{rev}0"),
            &"g".repeat(LEN),
            "",
        ] {
            let err = bad.parse::<Rev>().unwrap_err().to_string();
            assert!(err.contains("lowercase hex characters"), "{bad}: {err}");
        }
    }

    // The lock writes a revision through serde, so the rendered form is the
    // committed bytes: a document round-trips through the parsed value
    // unchanged.
    #[test]
    fn revision_serializes_as_the_text_it_parsed() {
        let rev = "\"e4bae1bd10c9c57b2cf517953ab70060a828ee6f\"";
        let parsed: Rev = serde_json::from_str(rev).unwrap();
        assert_eq!(serde_json::to_string(&parsed).unwrap(), rev);
    }
}
