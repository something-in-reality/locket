//! [`Topic`], the name a record is appended under, and [`Prefix`], a path that holds topics.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::{Error, Result};

/// The longest topic, in bytes: with the store's prefix of a topic's keyspace, fjall's 255.
pub const MAX_TOPIC: usize = 249;

/// The longest name of a topic's path: RFC 1035's limit of a label.
const MAX_NAME: usize = 63;

/// What separates the names of a topic's path.
pub(crate) const SEPARATOR: char = '/';

/// A topic: a path of names, each a DNS label of lowercase letters, digits and `-` that begins
/// and ends with a letter or digit, joined by `/`, at most [`MAX_TOPIC`] bytes.
///
/// The core's topics are single names (`declaration`, `status`); every other topic lies under a
/// prefix of a unit's, as `runner/site/pages`. A topic parses once: `FromStr`, serde and
/// [`Topic::from_static`] refuse any other text, so the log, its clients and its readers hold
/// valid topics alone.
///
/// # Examples
///
/// ```
/// use log::Topic;
///
/// const STATUS: Topic = Topic::from_static("status");
/// let pages: Topic = "runner/site/pages".parse()?;
/// assert_eq!(pages.as_str(), "runner/site/pages");
/// assert_eq!(pages.names().collect::<Vec<_>>(), ["runner", "site", "pages"]);
/// assert_eq!(STATUS.names().count(), 1);
/// for refused in ["", "/", "Status", "site/", "site//pages", "-site"] {
///     assert!(refused.parse::<Topic>().is_err(), "{refused}");
/// }
/// # Ok::<(), log::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Topic(Cow<'static, str>);

impl Topic {
    /// Returns the topic `text`.
    ///
    /// # Panics
    ///
    /// Panics if `text` is not a topic, at compile time for a constant.
    #[must_use]
    pub const fn from_static(text: &'static str) -> Topic {
        assert!(is_topic(text), "expected a topic, a path of names");
        Topic(Cow::Borrowed(text))
    }

    /// Returns the topic's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the names of the topic's path, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.split(SEPARATOR)
    }
}

/// Returns whether `text` is a path of names at most [`MAX_TOPIC`] bytes long.
const fn is_topic(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_TOPIC {
        return false;
    }
    let mut start = 0;
    let mut index = 0;
    while index <= bytes.len() {
        if index == bytes.len() || bytes[index] == SEPARATOR as u8 {
            if !is_name(bytes, start, index) {
                return false;
            }
            start = index + 1;
        }
        index += 1;
    }
    true
}

/// Returns whether `bytes[start..end]` is a DNS label of lowercase letters, digits and `-`.
const fn is_name(bytes: &[u8], start: usize, end: usize) -> bool {
    if end <= start || end - start > MAX_NAME {
        return false;
    }
    if bytes[start] == b'-' || bytes[end - 1] == b'-' {
        return false;
    }
    let mut index = start;
    while index < end {
        let byte = bytes[index];
        if !(byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-') {
            return false;
        }
        index += 1;
    }
    true
}

impl FromStr for Topic {
    type Err = Error;

    /// Parses a topic.
    ///
    /// # Errors
    ///
    /// [`Error::Topic`] if the text is not a path of names at most [`MAX_TOPIC`] bytes long.
    fn from_str(text: &str) -> Result<Self> {
        if !is_topic(text) {
            return Err(Error::Topic {
                found: text.to_owned(),
            });
        }
        Ok(Topic(Cow::Owned(text.to_owned())))
    }
}

impl fmt::Display for Topic {
    /// Writes the topic's text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A prefix of topics: a path of names, as a [`Topic`] is, which holds the topic of its own path
/// and every topic below it. A unit's grant names its topics by prefix, the entries naming the
/// blobs it keeps among them.
///
/// # Examples
///
/// ```
/// use log::Prefix;
///
/// const SITE: Prefix = Prefix::from_static("runner/site");
/// assert!(SITE.contains(&"runner/site".parse()?));
/// assert!(SITE.contains(&"runner/site/pages".parse()?));
/// assert!(!SITE.contains(&"runner/sites".parse()?));
/// assert!(!SITE.contains(&"runner".parse()?));
/// assert!(SITE.overlaps(&Prefix::from_static("runner")));
/// # Ok::<(), log::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Prefix(Topic);

impl Prefix {
    /// Returns the prefix `text`.
    ///
    /// # Panics
    ///
    /// Panics if `text` is not a path of names, at compile time for a constant.
    #[must_use]
    pub const fn from_static(text: &'static str) -> Prefix {
        Prefix(Topic::from_static(text))
    }

    /// Returns the topic of the prefix's own path.
    #[must_use]
    pub fn as_topic(&self) -> &Topic {
        &self.0
    }

    /// Returns whether `topic` lies under the prefix: its path begins with the prefix's names.
    #[must_use]
    pub fn contains(&self, topic: &Topic) -> bool {
        let mut names = topic.names();
        self.0.names().all(|name| names.next() == Some(name))
    }

    /// Returns whether a topic lies under both prefixes: one holds the other.
    #[must_use]
    pub fn overlaps(&self, other: &Prefix) -> bool {
        self.contains(&other.0) || other.contains(&self.0)
    }
}

impl From<Topic> for Prefix {
    /// Returns the prefix of `topic`'s path, which holds `topic` and every topic below it.
    fn from(topic: Topic) -> Prefix {
        Prefix(topic)
    }
}

impl FromStr for Prefix {
    type Err = Error;

    /// Parses a prefix, as a [`Topic`] parses.
    ///
    /// # Errors
    ///
    /// [`Error::Topic`] if the text is not a path of names at most [`MAX_TOPIC`] bytes long.
    fn from_str(text: &str) -> Result<Self> {
        text.parse().map(Prefix)
    }
}

impl fmt::Display for Prefix {
    /// Writes the prefix's path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A topic is a path of DNS labels: each text whose name is empty, too long, or holds a
    // character no label holds, or whose path is too long, is refused by name.
    #[test]
    fn a_topic_is_a_path_of_names() {
        let long_name = "a".repeat(MAX_NAME + 1);
        let long_path = ["a"; MAX_TOPIC / 2 + 2].join("/");
        for refused in [
            "",
            "/",
            "a/",
            "/a",
            "a//b",
            "A",
            "a_b",
            "a.b",
            "-a",
            "a-",
            "a/-b",
            long_name.as_str(),
            long_path.as_str(),
        ] {
            let parsed = refused.parse::<Topic>();
            assert!(
                matches!(&parsed, Err(Error::Topic { found }) if found == refused),
                "{refused:?}: {parsed:?}"
            );
        }
        let longest = ["a"; MAX_TOPIC / 2 + 2].join("/")[..MAX_TOPIC].to_owned();
        for accepted in ["a", "0", "a-b/c/012", "runner/site/pages", &longest] {
            let topic: Topic = accepted.parse().expect(accepted);
            assert_eq!(topic.as_str(), accepted);
        }
        assert_eq!(
            Topic::from_static("status"),
            "status".parse().expect("a topic")
        );
    }

    // A constant topic that is no path of names fails where it is made.
    #[test]
    #[should_panic(expected = "expected a topic")]
    fn static_topic_of_no_path_panics() {
        let _ = Topic::from_static(std::hint::black_box("status/"));
    }

    // A topic decodes from its text alone, and refuses other text as it is decoded.
    #[test]
    fn a_topic_decodes_as_it_parses() {
        let topic: Topic = "runner/site".parse().expect("a topic");
        let bytes = postcard::to_allocvec(&topic).expect("a topic encodes");
        let read: Topic = postcard::from_bytes(&bytes).expect("a topic decodes");
        assert_eq!(read, topic);
        let bytes = postcard::to_allocvec("Runner").expect("a string encodes");
        assert!(postcard::from_bytes::<Topic>(&bytes).is_err());
    }
}
