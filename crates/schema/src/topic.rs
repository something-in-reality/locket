//! [`TopicName`], the name an event is published under, and [`Retention`], a topic's retention.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;
use std::str::FromStr;

use jiff::{Span, SpanRelativeTo};
use postcard_schema::Schema;
use postcard_schema::schema::NamedType;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::ParseError;

/// The maximum length of a topic, in bytes.
const MAX_TOPIC: usize = 228;

/// A topic: a WIT package name, `namespace:name`, with its major version if it has one, such as
/// `locket:status` or `locket:build@1`, at most 228 bytes.
///
/// The namespace and the name are each a WIT label: words of lowercase letters and digits, each
/// starting with a letter, joined by `-`. A topic is written and read as its text, and encoded in
/// postcard as a string. Deserializing parses the text.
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
    /// Panics if `name` is not a topic. In a constant, this is a compile-time error.
    ///
    /// # Examples
    ///
    /// A constant that is not a topic fails to compile:
    ///
    /// ```compile_fail,E0080
    /// const TOPIC: schema::TopicName = schema::TopicName::from_static("locket:Status");
    /// ```
    #[must_use]
    pub const fn from_static(name: &'static str) -> TopicName {
        assert!(is_topic(name.as_bytes()), "a topic is a package's name");
        TopicName(Cow::Borrowed(name))
    }

    /// Returns the text of the topic.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Returns whether `bytes` are `namespace:name`, optionally followed by `@` and a major version,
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

/// Returns the position of the first `byte` in `bytes`, starting at `from`.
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
/// digits, each starting with a letter, joined by `-`.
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

/// Returns whether `bytes` from `start` are a major version: digits without a leading zero.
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
    type Err = ParseError;

    /// Parses a topic.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the text is not a package name of at most 228 bytes.
    fn from_str(text: &str) -> Result<TopicName, ParseError> {
        if is_topic(text.as_bytes()) {
            Ok(TopicName(Cow::Owned(text.to_owned())))
        } else {
            Err(ParseError::new("topic", text))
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

/// Allows indexing a `BTreeMap<TopicName, _>` by `&str`. `Eq`, `Ord` and `Hash` agree with those
/// of `str`, as `Borrow` requires.
impl Borrow<str> for TopicName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TopicName {
    /// Writes the text of the topic.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Schema for TopicName {
    /// The schema of a string, because a topic is written as its text.
    const SCHEMA: &'static NamedType = String::SCHEMA;
}

/// How long a topic keeps its events, in Kafka's terms: forever, for a retention period, or,
/// with compaction, the latest event of each key. `component.toml` configures it as
/// `retention`, set to a period or `forever`, or as `compact = true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Retention {
    /// Every event is kept forever.
    Forever,
    /// The latest event of each key, and every event of the empty key, is kept: an event is
    /// removed when a newer event with the same key is published.
    Compact,
    /// The events within the period, in seconds, before the database's current time are kept.
    Period(u64),
}

impl fmt::Display for Retention {
    /// Writes `forever`, `compact`, or the period in seconds, such as `2592000s`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Retention::Forever => f.write_str("forever"),
            Retention::Compact => f.write_str("compact"),
            Retention::Period(seconds) => write!(f, "{seconds}s"),
        }
    }
}

impl FromStr for Retention {
    type Err = ParseError;

    /// Parses the value of `retention`: `forever`, or a period in jiff's span format, such as
    /// `30 days` or `720h`.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for other text, and for a period that is not a positive whole
    /// number of seconds.
    fn from_str(text: &str) -> Result<Retention, ParseError> {
        let refused = || ParseError::new("retention: `forever` or a period, as `30 days`", text);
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
    use std::assert_matches;

    use expect_test::expect;

    use super::*;

    #[test]
    fn a_topic_name_is_a_wit_package_name() {
        let longest = format!("locket:{}", "a".repeat(MAX_TOPIC - "locket:".len()));
        let long = format!("{longest}a");
        for name in [
            "locket:status",
            "locket:build@2",
            "verify:proof-request@10",
            longest.as_str(),
        ] {
            assert_eq!(
                name.parse::<TopicName>()
                    .expect("a package's name")
                    .as_str(),
                name
            );
        }
        for refused in [
            "",
            "status",
            "Locket:status",
            "locket:-status",
            "locket:2fa",
            "locket:status@",
            "locket:status@01",
            "locket:status@1.0.0",
            "a:b:c",
            long.as_str(),
        ] {
            assert_matches!(refused.parse::<TopicName>(), Err(ParseError { .. }));
        }
    }

    #[test]
    fn a_retention_is_forever_compact_or_a_positive_period() {
        assert_matches!("forever".parse::<Retention>(), Ok(Retention::Forever));
        assert_matches!(
            "30 days".parse::<Retention>(),
            Ok(Retention::Period(2_592_000))
        );
        assert_matches!(
            "720h".parse::<Retention>(),
            Ok(Retention::Period(2_592_000))
        );
        for refused in ["0s", "-1 day", "a month or so"] {
            assert_matches!(refused.parse::<Retention>(), Err(ParseError { .. }));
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
