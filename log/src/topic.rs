//! [`Topic`], the name an event is appended under.

use std::fmt;
use std::str::FromStr;

use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::Error;

/// The longest topic, in bytes: with the prefix of its keyspace, `<generation>.topic.`, fjall's
/// 255.
pub(crate) const MAX_TOPIC: usize = 228;

/// A topic: a WIT package's name, `namespace:name`, with its major version where it has one, as
/// `locket:status` or `locket:run@1`, at most 228 bytes.
///
/// Each of the namespace and the name is a WIT label: words of lowercase letters and digits, each
/// beginning with a letter, joined by `-`. `FromStr` and serde refuse any other text, so the log
/// and its clients hold valid topics alone.
///
/// # Examples
///
/// ```
/// use log::Topic;
///
/// let status: Topic = "locket:status".parse()?;
/// assert_eq!(status.as_ref(), "locket:status");
/// assert!("locket:run@1".parse::<Topic>().is_ok());
/// for refused in ["", "status", "Locket:status", "locket:-status", "locket:status@", "a:b:c"] {
///     assert!(refused.parse::<Topic>().is_err(), "{refused}");
/// }
/// # Ok::<(), log::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Topic(String);

impl FromStr for Topic {
    type Err = Error;

    /// Parses a topic.
    ///
    /// # Errors
    ///
    /// [`Error::Topic`] if the text is not a package's name at most 228 bytes long.
    fn from_str(text: &str) -> Result<Self, Error> {
        if text.len() > MAX_TOPIC || !is_topic(text) {
            return Err(Error::Topic {
                found: text.to_owned(),
            });
        }
        Ok(Topic(text.to_owned()))
    }
}

/// Returns whether `text` is `namespace:name`, with `@` and a major version where it has one.
fn is_topic(text: &str) -> bool {
    let (package, version) = text.split_once('@').unwrap_or((text, "0"));
    let major = !version.is_empty()
        && version.bytes().all(|byte| byte.is_ascii_digit())
        && (version == "0" || !version.starts_with('0'));
    let named = package
        .split_once(':')
        .is_some_and(|(namespace, name)| is_label(namespace) && is_label(name));
    major && named
}

/// Returns whether `text` is a WIT label: words of lowercase letters and digits, each beginning
/// with a letter, joined by `-`.
fn is_label(text: &str) -> bool {
    text.split('-').all(|word| {
        let mut bytes = word.bytes();
        bytes.next().is_some_and(|first| first.is_ascii_lowercase())
            && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

impl AsRef<str> for Topic {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Topic {
    /// Writes the topic's text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A topic is a package's name with an optional major version; any other text is refused by
    // name.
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
                matches!(&parsed, Err(Error::Topic { found }) if found == refused),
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
            assert_eq!(topic.as_ref(), accepted);
        }
    }

    // A topic decodes from its text alone, and refuses other text as it is decoded.
    #[test]
    fn a_topic_decodes_as_it_parses() {
        let topic: Topic = "locket:status".parse().expect("a topic");
        let bytes = postcard::to_allocvec(&topic).expect("a topic encodes");
        let read: Topic = postcard::from_bytes(&bytes).expect("a topic decodes");
        assert_eq!(read, topic);
        let bytes = postcard::to_allocvec("locket").expect("a string encodes");
        assert!(postcard::from_bytes::<Topic>(&bytes).is_err());
    }
}
