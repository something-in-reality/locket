//! [`TopicName`], the name an event is published under, and [`Retention`], a topic's retention.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use jiff::{Span, SpanRelativeTo};
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::ParseError;

/// The maximum length of a topic, in bytes.
const MAX_TOPIC: usize = 228;

/// A topic: `<namespace>.<name>.v<major>`, such as `locket.status.v1`, in at most 228 bytes. The
/// major version names the shape of the topic's events, so a changed shape is a new topic.
///
/// The namespace and the name are each a label: words of lowercase letters and digits, each
/// starting with a letter, joined by `-`. The major version has no leading zero. A topic is
/// written and read as its text, and encoded in postcard as a string. Deserializing parses the
/// text.
///
/// # Examples
///
/// ```
/// use schema::TopicName;
///
/// const STATUS: TopicName = TopicName::from_static("locket.status.v1");
/// assert_eq!("locket.status.v1".parse::<TopicName>()?, STATUS);
/// for refused in ["", "locket.status", "Locket.status.v1", "locket.-status.v1", "locket:status@1"] {
///     assert!(refused.parse::<TopicName>().is_err(), "{refused}");
/// }
/// # Ok::<(), schema::Error>(())
/// ```
///
/// A constant that is not a topic fails to compile:
///
/// ```compile_fail,E0080
/// const TOPIC: schema::TopicName = schema::TopicName::from_static("locket.Status.v5");
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct TopicName(Cow<'static, str>);

/// Returns whether `bytes` are `namespace.name.v<major>`, in at most [`MAX_TOPIC`] bytes.
const fn is_topic(bytes: &[u8]) -> bool {
    if bytes.len() > MAX_TOPIC {
        return false;
    }
    let Some(dot) = position(bytes, b'.', 0) else {
        return false;
    };
    let Some(version) = position(bytes, b'.', dot + 1) else {
        return false;
    };
    is_label(bytes, 0, dot)
        && is_label(bytes, dot + 1, version)
        && version + 1 < bytes.len()
        && bytes[version + 1] == b'v'
        && is_major(bytes, version + 2)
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

/// Returns whether `bytes` from `start` to `end` are a label: words of lowercase letters and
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

identity::text!(
    TopicName,
    is_topic,
    "a topic is `<namespace>.<name>.v<major>`",
    ParseError,
    |text| ParseError::new("topic", text)
);

impl TopicName {
    /// Returns the topic's namespace, such as `locket` for `locket.status.v1`.
    #[must_use]
    pub fn namespace(&self) -> &str {
        (self.0.split_once('.')).map_or(&self.0, |(namespace, _)| namespace)
    }
}

/// How long a topic keeps its events, in Kafka's terms: forever, for a retention period, or,
/// with compaction, the latest event of each key. `component.toml` configures it as
/// `retention`, set to a period or `forever`, or as `compact = true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Retention {
    /// Every event is kept forever.
    Forever,
    /// The newest event of each key, and the newest event without a key, is kept: an event is
    /// removed once a newer event of its key, or without a key as it is, is published.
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
        let period = period.map_err(|_| refused())?;
        let whole = period.subsec_nanos() == 0;
        u64::try_from(period.as_secs())
            .ok()
            .filter(|&seconds| seconds > 0 && whole)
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
    fn a_topic_is_a_namespace_a_name_and_a_major_version() {
        let longest = format!("locket.{}.v1", "a".repeat(MAX_TOPIC - "locket..v1".len()));
        let long = format!("{longest}0");
        for name in [
            "locket.status.v1",
            "locket.thing.v0",
            "verify.proof-request.v10",
            longest.as_str(),
        ] {
            assert_eq!(name.parse::<TopicName>().expect("a topic").as_str(), name);
        }
        for refused in [
            "",
            "status",
            "locket.status",
            "locket.status.",
            "locket.status.v",
            "locket.status.4",
            "locket.status.v01",
            "locket.status.v1.0",
            "Locket.status.v1",
            "locket.-status.v1",
            "locket.2fa.v1",
            "locket:status@1",
            "a.b.c.v1",
            long.as_str(),
        ] {
            assert_matches!(refused.parse::<TopicName>(), Err(ParseError { .. }));
        }
    }

    #[test]
    fn a_retention_is_forever_or_a_positive_whole_number_of_seconds() {
        assert_matches!("forever".parse::<Retention>(), Ok(Retention::Forever));
        assert_matches!(
            "30 days".parse::<Retention>(),
            Ok(Retention::Period(2_592_000))
        );
        assert_matches!(
            "720h".parse::<Retention>(),
            Ok(Retention::Period(2_592_000))
        );
        for refused in ["0s", "-1 day", "1500ms", "1.5s", "a month or so"] {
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
