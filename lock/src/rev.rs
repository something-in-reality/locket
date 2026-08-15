//! The git revision: one spelling of an object id for everything the lock
//! pins and everything the builder polls.

use std::fmt;
use std::str::FromStr;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// The characters an object id is written in. The full id — an abbreviation
/// names a different commit as a repository grows.
const LEN: usize = 40;

/// A git object id, as `git rev-parse` prints one: forty lowercase hex
/// characters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Rev(String);

impl Rev {
    /// The revision as the lock writes it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Rev {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let hex = text.len() == LEN && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !hex {
            bail!(
                "`{text}` is no revision; a revision is {LEN} lowercase hex characters — pass \
                 the id `git rev-parse HEAD` prints, then re-run"
            );
        }
        Ok(Rev(text.to_owned()))
    }
}

impl TryFrom<String> for Rev {
    type Error = anyhow::Error;

    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<Rev> for String {
    fn from(rev: Rev) -> String {
        rev.0
    }
}

impl fmt::Display for Rev {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `pad`, not `write_str`, so width and alignment flags apply.
        f.pad(&self.0)
    }
}

impl AsRef<str> for Rev {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A revision is the full object id in lowercase hex, and the text it
    /// renders to parses back to it. Anything shorter, longer, uppercase or
    /// non-hex is refused where it is written.
    #[test]
    fn a_revision_is_forty_lowercase_hex_characters() {
        let rev = "e4bae1bd10c9c57b2cf517953ab70060a828ee6f";
        assert_eq!(rev.parse::<Rev>().unwrap().to_string(), rev);
        assert_eq!(rev.parse::<Rev>().unwrap().as_str(), rev);
        for bad in [
            "e4bae1bd",
            &rev.to_uppercase(),
            &format!("{rev}0"),
            &"g".repeat(LEN),
            "",
        ] {
            let err = bad.parse::<Rev>().unwrap_err().to_string();
            assert!(err.contains("then re-run"), "{bad}: {err}");
        }
    }
}
