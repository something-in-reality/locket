//! [`Topic`], the name an event is published under, and [`Keep`], what a topic keeps.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;
use std::str::FromStr;

use jiff::{Span, SpanRelativeTo};
use postcard_schema::Schema;
use postcard_schema::schema::NamedType;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Error, Result};

/// The longest topic, in bytes: with the prefix of its keyspace in the log's store,
/// `<generation>.topic.`, fjall's 255.
const MAX_TOPIC: usize = 228;

/// A topic: a WIT package's name, `namespace:name`, with its major version where it has one, as
/// `locket:status` or `locket:build@1`, at most 228 bytes. A container is a topic.
///
/// Each of the namespace and the name is a WIT label: words of lowercase letters and digits, each
/// beginning with a letter, joined by `-`. It is written and read as its text, and its postcard is
/// a string's. Deserializing parses.
///
/// # Examples
///
/// ```
/// use schema::Topic;
///
/// const STATUS: Topic = Topic::from_static("locket:status");
/// assert_eq!("locket:status".parse::<Topic>()?, STATUS);
/// assert!("locket:build@1".parse::<Topic>().is_ok());
/// for refused in ["", "status", "Locket:status", "locket:-status", "locket:status@", "a:b:c"] {
///     assert!(refused.parse::<Topic>().is_err(), "{refused}");
/// }
/// # Ok::<(), schema::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Topic(Cow<'static, str>);

impl Topic {
    /// Returns the topic `name`.
    ///
    /// # Panics
    ///
    /// Panics where `name` is not a topic: at compile time in a constant.
    #[must_use]
    pub const fn from_static(name: &'static str) -> Topic {
        assert!(is_topic(name.as_bytes()), "a topic is a package's name");
        Topic(Cow::Borrowed(name))
    }

    /// Returns the topic's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Returns whether `bytes` are `namespace:name`, with `@` and a major version where it has one,
/// in at most [`MAX_TOPIC`] bytes.
const fn is_topic(bytes: &[u8]) -> bool {
    if bytes.len() > MAX_TOPIC {
        return false;
    }
    let Some(colon) = position(bytes, b':', 0) else {
        return false;
    };
    let end = match position(bytes, b'@', colon) {
        Some(at) => at,
        None => bytes.len(),
    };
    is_label(bytes, 0, colon)
        && is_label(bytes, colon + 1, end)
        && (end == bytes.len() || is_major(bytes, end + 1))
}

/// Returns the position of the first `byte` of `bytes` from `from`.
const fn position(bytes: &[u8], byte: u8, from: usize) -> Option<usize> {
    let mut at = from;
    while at < bytes.len() {
        if bytes[at] == byte {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// Returns whether `bytes` from `start` to `end` are a WIT label: words of lowercase letters and
/// digits, each beginning with a letter, joined by `-`.
const fn is_label(bytes: &[u8], start: usize, end: usize) -> bool {
    let (mut at, mut word) = (start, false);
    while at < end {
        let byte = bytes[at];
        word = match (word, byte) {
            (true, b'-') => false,
            (false, _) if byte.is_ascii_lowercase() => true,
            (true, _) if byte.is_ascii_lowercase() || byte.is_ascii_digit() => true,
            _ => return false,
        };
        at += 1;
    }
    word
}

/// Returns whether `bytes` from `start` are a major version: digits, with no leading zero.
const fn is_major(bytes: &[u8], start: usize) -> bool {
    if start >= bytes.len() || (bytes[start] == b'0' && start + 1 < bytes.len()) {
        return false;
    }
    let mut at = start;
    while at < bytes.len() {
        if !bytes[at].is_ascii_digit() {
            return false;
        }
        at += 1;
    }
    true
}

impl FromStr for Topic {
    type Err = Error;

    /// Parses a topic.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the text is not a package's name at most 228 bytes long.
    fn from_str(text: &str) -> Result<Topic> {
        if is_topic(text.as_bytes()) {
            Ok(Topic(Cow::Owned(text.to_owned())))
        } else {
            Err(Error::Reject(format!("invalid topic `{text}`")))
        }
    }
}

impl Deref for Topic {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Topic {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Indexes a `BTreeMap<Topic, _>` by `&str`. `Eq`, `Ord` and `Hash` agree with `str`'s, as
/// `Borrow` requires.
impl Borrow<str> for Topic {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Topic {
    /// Writes the topic's text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Schema for Topic {
    /// A string's: a topic is written as its text.
    const SCHEMA: &'static NamedType = String::SCHEMA;
}

/// What a topic keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Keep {
    /// Every event.
    Every,
    /// The newest event of each key, and every event of the empty key: an event of a key is
    /// removed as a newer event of its key is published.
    Newest,
    /// The events of the period, in seconds, before the log's time.
    Period(u64),
}

impl fmt::Display for Keep {
    /// Writes what the topic keeps as `component.toml` states it: `every`, `newest`, or the
    /// period in seconds, as `2592000s`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Keep::Every => f.write_str("every"),
            Keep::Newest => f.write_str("newest"),
            Keep::Period(seconds) => write!(f, "{seconds}s"),
        }
    }
}

impl FromStr for Keep {
    type Err = Error;

    /// Parses `every`, `newest`, or a period as jiff writes a span: `30 days`, `720h`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] for other text, and for a period that is not a positive whole
    /// number of seconds.
    fn from_str(text: &str) -> Result<Keep> {
        let refused = || {
            Error::Reject(format!(
                "expected `every`, `newest` or a period, as `30 days`, found `{text}`"
            ))
        };
        match text {
            "every" => Ok(Keep::Every),
            "newest" => Ok(Keep::Newest),
            _ => {
                let period = text.parse::<Span>().map_err(|_| refused())?;
                let period = period.to_duration(SpanRelativeTo::days_are_24_hours());
                let seconds = period.map_err(|_| refused())?.as_secs();
                u64::try_from(seconds)
                    .ok()
                    .filter(|&seconds| seconds > 0)
                    .map(Keep::Period)
                    .ok_or_else(refused)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    // A topic is a package's name with an optional major version; any other text is refused.
    #[test]
    fn a_topic_is_a_package_name() {
        let long = format!("locket:{}", "a".repeat(MAX_TOPIC));
        for refused in [
            "",
            ":",
            "locket",
            "locket:",
            ":status",
            "Locket:status",
            "locket:status-",
            "locket:-status",
            "locket:a--b",
            "locket:1status",
            "locket:sta_tus",
            "locket:status@",
            "locket:status@01",
            "locket:status@1.0",
            "locket:status:extra",
            long.as_str(),
        ] {
            let parsed = refused.parse::<Topic>();
            assert!(
                matches!(&parsed, Err(Error::Reject(_))),
                "{refused:?}: {parsed:?}"
            );
        }
        for accepted in [
            "locket:status",
            "locket:dead-letter@1",
            "verify:prover2@0",
            "a:b@10",
        ] {
            let topic: Topic = accepted.parse().expect(accepted);
            assert_eq!(topic.as_str(), accepted);
        }
    }

    // A topic's postcard is its text's, and decoding refuses other text.
    #[test]
    fn a_topic_decodes_as_it_parses() {
        let topic = Topic::from_static("locket:status");
        assert_eq!(crate::encode(&topic), crate::encode("locket:status"));
        assert_eq!(crate::decode::<Topic>(&crate::encode(&topic)), Ok(topic));
        assert!(crate::decode::<Topic>(&crate::encode("locket")).is_err());
    }

    // What a topic keeps is read as written, and a period of no whole second is refused.
    #[test]
    fn a_keep_is_written_and_parsed() {
        let month = Keep::Period(30 * 24 * 60 * 60);
        assert_eq!("30 days".parse::<Keep>(), Ok(month));
        for keep in [Keep::Every, Keep::Newest, month] {
            assert_eq!(keep.to_string().parse::<Keep>(), Ok(keep));
        }
        for refused in ["often", "0s", "-1 day", "1ms"] {
            assert!(refused.parse::<Keep>().is_err(), "{refused}");
        }
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Keep a0948be72b67b819
        "#]]
        .assert_eq(&schemas!(Keep));
    }
}
