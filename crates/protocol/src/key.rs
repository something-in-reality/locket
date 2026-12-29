use std::fmt;

/// The name of a value: `<type>/<id>`, or `<type>` if the type has one value.
///
/// Like a path, a key consists of segments, and is a prefix of the keys below it. Keys are ordered by
/// their segments, so the keys below a prefix follow it without a gap.
///
/// # Examples
///
/// ```
/// use locket_protocol::Key;
///
/// let key = Key::from("failed-unit@1/server/stalwart.service");
/// assert_eq!(key.type_name(), "failed-unit@1");
/// assert_eq!(key.id(), "server/stalwart.service");
/// assert_eq!(key.to_string(), "failed-unit@1/server/stalwart.service");
///
/// assert!(key.starts_with(&Key::from("failed-unit@1/server")));
/// assert!(!key.starts_with(&Key::from("failed-unit@1/serv")));
/// assert!(key.starts_with(&Key::ALL));
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(from = "String", into = "String"))]
pub struct Key(Vec<String>);

impl Key {
    /// The prefix of every key.
    pub const ALL: Self = Self(Vec::new());

    /// Returns the name and the major version of the type, such as `switched@1`.
    #[must_use]
    pub fn type_name(&self) -> &str {
        self.0.first().map_or("", String::as_str)
    }

    /// Returns the part after the type, or an empty string if the type has one value.
    #[must_use]
    pub fn id(&self) -> String {
        self.0.get(1..).unwrap_or_default().join("/")
    }

    /// Returns whether `prefix` is this key or a key above it.
    #[must_use]
    pub fn starts_with(&self, prefix: &Self) -> bool {
        if prefix.0.len() > self.0.len() {
            return false;
        }
        let mut index = 0;
        while index < prefix.0.len() {
            if prefix.0[index] != self.0[index] {
                return false;
            }
            index += 1;
        }
        true
    }
}

/// Separates the text at each `/`. An empty text is [`Key::ALL`].
impl From<&str> for Key {
    fn from(text: &str) -> Self {
        if text.is_empty() { Self::ALL } else { Self(text.split('/').map(str::to_owned).collect()) }
    }
}

impl From<String> for Key {
    fn from(text: String) -> Self {
        text.as_str().into()
    }
}

impl From<Key> for String {
    fn from(key: Key) -> Self {
        key.0.join("/")
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0.join("/"))
    }
}

/// The place of an event in the log.
///
/// A later event has a greater position. Positions are not consecutive for a reader, and the number
/// has no other meaning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Position(u64);

impl Position {
    /// Returns the position after this one.
    #[must_use]
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

impl From<u64> for Position {
    fn from(position: u64) -> Self {
        Self(position)
    }
}

impl From<Position> for u64 {
    fn from(position: Position) -> Self {
        position.0
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
