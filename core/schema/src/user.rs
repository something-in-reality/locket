//! [`UserName`]: the name of a user of a host.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::ParseError;

/// The name of a user of a host: lowercase letters, digits, underscores and dashes, beginning with
/// a letter or an underscore, and at most 32 characters, as `useradd` accepts.
///
/// # Examples
///
/// ```
/// use schema::UserName;
///
/// assert_eq!("alice".parse::<UserName>()?.as_str(), "alice");
/// assert!("_build".parse::<UserName>().is_ok());
/// assert!("Alice".parse::<UserName>().is_err());
/// # Ok::<(), schema::ParseError>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct UserName(String);

impl Schema for UserName {
    const SCHEMA: &'static postcard_schema::schema::NamedType = String::SCHEMA;
}

impl UserName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for UserName {
    type Err = ParseError;

    /// Parses a user's name.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the text is not a valid user name.
    fn from_str(text: &str) -> Result<UserName, ParseError> {
        let first = text
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_');
        let rest = text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b));
        if first && rest && text.len() <= 32 {
            Ok(UserName(text.to_owned()))
        } else {
            Err(ParseError::new(
                "user name: lowercase letters, digits, underscores and dashes, starting with a \
                 letter or underscore, at most 32 characters",
                text,
            ))
        }
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl proptest::arbitrary::Arbitrary for UserName {
    type Parameters = ();
    type Strategy = proptest::strategy::BoxedStrategy<UserName>;

    /// Returns a strategy of user names.
    fn arbitrary_with((): Self::Parameters) -> Self::Strategy {
        use proptest::strategy::Strategy as _;

        "[a-z_][a-z0-9_-]{0,31}"
            .prop_map(|text| text.parse().expect("the grammar generates user names"))
            .boxed()
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}
