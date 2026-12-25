//! [`TopicName`] and [`Retention`].

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use jiff::{Span, SpanRelativeTo};
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::ParseError;

const MAX_TOPIC: usize = 228;

/// The name of a topic: `<namespace>.<name>.v<major>`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct TopicName(Cow<'static, str>);

const fn is_topic(text: &str) -> bool {
    let bytes = text.as_bytes();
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

/// Whether `bytes[start..end]` is a label: words of lowercase letters and digits, each beginning
/// with a letter, joined by `-`.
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
    #[must_use]
    pub fn namespace(&self) -> &str {
        (self.0.split_once('.')).map_or(&self.0, |(namespace, _)| namespace)
    }
}

/// How long a topic keeps an event once there is a newer one of its key. Events without a key count as
/// those of one key. The newest of each key is always kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Retention {
    Forever,
    /// This many seconds; with 0 a topic keeps the newest event of each key alone.
    Period(u64),
}

impl fmt::Display for Retention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Retention::Forever => f.write_str("forever"),
            Retention::Period(seconds) => write!(f, "{seconds}s"),
        }
    }
}

impl FromStr for Retention {
    type Err = ParseError;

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
            .filter(|_| whole)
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
            "locket.status.v2",
            "locket.resource.v0",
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
            "locket.status.v2.0",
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
    fn a_retention_is_forever_or_a_whole_number_of_seconds() {
        assert_matches!("forever".parse::<Retention>(), Ok(Retention::Forever));
        assert_matches!(
            "30 days".parse::<Retention>(),
            Ok(Retention::Period(2_592_000))
        );
        assert_matches!(
            "720h".parse::<Retention>(),
            Ok(Retention::Period(2_592_000))
        );
        assert_matches!("0s".parse::<Retention>(), Ok(Retention::Period(0)));
        for refused in ["-1 day", "1500ms", "1.5s", "a month or so"] {
            assert_matches!(refused.parse::<Retention>(), Err(ParseError { .. }));
        }
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Retention b5e16b409c9d6b1b
        "#]]
        .assert_eq(&schemas!(Retention));
    }
}
