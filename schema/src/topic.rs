//! [`TopicName`], the name an event is published under, and [`Retention`], what a topic keeps.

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
/// use schema::TopicName;
///
/// const STATUS: TopicName = TopicName::from_static("locket:status");
/// assert_eq!("locket:status".parse::<TopicName>()?, STATUS);
/// assert!("locket:build@1".parse::<TopicName>().is_ok());
/// for refused in ["", "status", "Locket:status", "locket:-status", "locket:status@", "a:b:c"] {
///     assert!(refused.parse::<TopicName>().is_err(), "{refused}");
/// }
/// # Ok::<(), schema::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct TopicName(Cow<'static, str>);

impl TopicName {
    /// Returns the topic `name`.
    ///
    /// # Panics
    ///
    /// Panics where `name` is not a topic: at compile time in a constant.
    #[must_use]
    pub const fn from_static(name: &'static str) -> TopicName {
        assert!(is_topic(name.as_bytes()), "a topic is a package's name");
        TopicName(Cow::Borrowed(name))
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

impl FromStr for TopicName {
    type Err = Error;

    /// Parses a topic.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the text is not a package's name at most 228 bytes long.
    fn from_str(text: &str) -> Result<TopicName> {
        if is_topic(text.as_bytes()) {
            Ok(TopicName(Cow::Owned(text.to_owned())))
        } else {
            Err(Error::Reject(format!("invalid topic `{text}`")))
        }
    }
}

impl Deref for TopicName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for TopicName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Indexes a `BTreeMap<TopicName, _>` by `&str`. `Eq`, `Ord` and `Hash` agree with `str`'s, as
/// `Borrow` requires.
impl Borrow<str> for TopicName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TopicName {
    /// Writes the topic's text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Schema for TopicName {
    /// A string's: a topic is written as its text.
    const SCHEMA: &'static NamedType = String::SCHEMA;
}

/// How long a topic keeps its events, in Kafka's terms: forever, the events of a retention
/// period, or, compacted, the newest event of each key. `component.toml` states it as
/// `retention`, a period or `forever`, or as `compact = true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Retention {
    /// Every event, forever.
    Forever,
    /// The newest event of each key, and every event of the empty key: an event of a key is
    /// removed as a newer event of its key is published.
    Compact,
    /// The events of the period, in seconds, before the log's time.
    Period(u64),
}

impl fmt::Display for Retention {
    /// Writes `forever`, `compact`, or the period in seconds, as `2592000s`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Retention::Forever => f.write_str("forever"),
            Retention::Compact => f.write_str("compact"),
            Retention::Period(seconds) => write!(f, "{seconds}s"),
        }
    }
}

impl FromStr for Retention {
    type Err = Error;

    /// Parses the value of `retention`: `forever`, or a period as jiff writes a span:
    /// `30 days`, `720h`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] for other text, and for a period that is not a positive whole
    /// number of seconds.
    fn from_str(text: &str) -> Result<Retention> {
        let refused = || {
            Error::Reject(format!(
                "expected `forever` or a period, as `30 days`, found `{text}`"
            ))
        };
        if text == "forever" {
            return Ok(Retention::Forever);
        }
        let period = text.parse::<Span>().map_err(|_| refused())?;
        let period = period.to_duration(SpanRelativeTo::days_are_24_hours());
        let seconds = period.map_err(|_| refused())?.as_secs();
        u64::try_from(seconds)
            .ok()
            .filter(|&seconds| seconds > 0)
            .map(Retention::Period)
            .ok_or_else(refused)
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
            let parsed = refused.parse::<TopicName>();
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
            let topic: TopicName = accepted.parse().expect(accepted);
            assert_eq!(topic.as_str(), accepted);
        }
    }

    // A topic's postcard is its text's, and decoding refuses other text.
    #[test]
    fn a_topic_decodes_as_it_parses() {
        let topic = TopicName::from_static("locket:status");
        assert_eq!(crate::encode(&topic), crate::encode("locket:status"));
        assert_eq!(
            crate::decode::<TopicName>(&crate::encode(&topic)),
            Ok(topic)
        );
        assert!(crate::decode::<TopicName>(&crate::encode("locket")).is_err());
    }

    // A retention is read as written, and a period of no whole second is refused.
    #[test]
    fn a_retention_is_written_and_parsed() {
        let month = Retention::Period(30 * 24 * 60 * 60);
        assert_eq!("30 days".parse::<Retention>(), Ok(month));
        for retention in [Retention::Forever, month] {
            assert_eq!(retention.to_string().parse::<Retention>(), Ok(retention));
        }
        for refused in ["often", "0s", "-1 day", "1ms"] {
            assert!(refused.parse::<Retention>().is_err(), "{refused}");
        }
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Retention a9ce67d1684f9ec9
        "#]]
        .assert_eq(&schemas!(Retention));
    }
}
