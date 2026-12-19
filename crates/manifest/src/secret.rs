//! A sealed file in the locket's directory: its name, its user, and its path.

use std::fmt;
use std::path::{Component as PathComponent, Path};
use std::str::FromStr;

use schema::{Name, ParseError};
use serde_with::{DeserializeFromStr, SerializeDisplay};

/// A secret's name: lowercase letters, digits, dots, dashes and underscores, beginning with a
/// letter or a digit. It is the stem of the secret's file and the name under which its host
/// places it.
///
/// # Examples
///
/// ```
/// use manifest::SecretName;
///
/// let name: SecretName = "resend-key".parse()?;
/// assert_eq!(name.as_str(), "resend-key");
/// assert!("../resend-key".parse::<SecretName>().is_err());
/// assert!(".resend-key".parse::<SecretName>().is_err());
/// # Ok::<(), manifest::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct SecretName(String);

impl SecretName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SecretName {
    type Err = ParseError;

    /// Parses a secret's name.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the text is not a valid secret name.
    fn from_str(text: &str) -> Result<SecretName, ParseError> {
        let first = text
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let rest = text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b));
        if first && rest {
            Ok(SecretName(text.to_owned()))
        } else {
            Err(ParseError::new(
                "secret name: lowercase letters, digits, dots, dashes and underscores, starting \
                 with a letter or digit",
                text,
            ))
        }
    }
}

impl fmt::Display for SecretName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// The name of a user of a host: lowercase letters, digits, underscores and dashes, beginning with
/// a letter or an underscore, and at most 32 characters, as `useradd` accepts.
///
/// # Examples
///
/// ```
/// use manifest::UserName;
///
/// assert_eq!("dyl".parse::<UserName>()?.as_str(), "dyl");
/// assert!("_build".parse::<UserName>().is_ok());
/// assert!("Dyl".parse::<UserName>().is_err());
/// # Ok::<(), manifest::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct UserName(String);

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

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A sealed file in the locket's directory, sealed under the locket's key with its path in the
/// directory as associated data.
///
/// # Examples
///
/// ```
/// use manifest::SecretFile;
///
/// let file: SecretFile = "modules/mail-server/stalwart/secrets/resend-key.secret".parse()?;
/// assert_eq!(file.to_string(), "modules/mail-server/stalwart/secrets/resend-key.secret");
/// assert!("users/dyl/home/.netrc.secret".parse::<SecretFile>().is_err());
/// # Ok::<(), manifest::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub enum SecretFile {
    /// `modules/<module>/<part>/secrets/<name>.secret`: a part's secret, read by each host that
    /// is the part.
    Module {
        /// The module.
        module: Name,
        /// The part that contains the file.
        part: Name,
        /// The secret.
        name: SecretName,
    },
    /// `users/<user>/secrets/<name>.secret`: a user's secret, read by each host of the user.
    User {
        /// The user.
        user: UserName,
        /// The secret.
        name: SecretName,
    },
    /// `accounts/<vendor>/token.secret`: a vendor's token, read by its provider only in the
    /// command.
    Token {
        /// The vendor.
        vendor: Name,
    },
}

impl SecretFile {
    /// The suffix of a sealed file.
    pub const SUFFIX: &'static str = ".secret";

    /// The directory that contains the secrets of a part or a user.
    pub const SECRETS: &'static str = "secrets";

    /// The stem of the file of a vendor's token.
    pub const TOKEN: &'static str = "token";
}

impl TryFrom<&Path> for SecretFile {
    type Error = ParseError;

    /// Parses the path of a sealed file in the locket's directory.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the path is not the path of a part's, a user's or a vendor's
    /// sealed file.
    fn try_from(path: &Path) -> Result<SecretFile, ParseError> {
        let refused = || {
            ParseError::new(
                "secret's path: `modules/<module>/<part>/secrets/<name>.secret`, \
                 `users/<user>/secrets/<name>.secret` or `accounts/<vendor>/token.secret`",
                path.display().to_string(),
            )
        };
        let names: Vec<&str> = path
            .components()
            .map(|component| match component {
                PathComponent::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect::<Option<_>>()
            .ok_or_else(refused)?;
        let named = |file: &str| -> Option<SecretName> {
            file.strip_suffix(SecretFile::SUFFIX)?.parse().ok()
        };
        let token = format!("{}{}", SecretFile::TOKEN, SecretFile::SUFFIX);
        match names[..] {
            ["modules", module, part, SecretFile::SECRETS, file] => Ok(SecretFile::Module {
                module: module.parse().map_err(|_| refused())?,
                part: part.parse().map_err(|_| refused())?,
                name: named(file).ok_or_else(refused)?,
            }),
            ["users", user, SecretFile::SECRETS, file] => Ok(SecretFile::User {
                user: user.parse().map_err(|_| refused())?,
                name: named(file).ok_or_else(refused)?,
            }),
            ["accounts", vendor, file] if file == token => Ok(SecretFile::Token {
                vendor: vendor.parse().map_err(|_| refused())?,
            }),
            _ => Err(refused()),
        }
    }
}

impl FromStr for SecretFile {
    type Err = ParseError;

    /// Parses the path of a sealed file, as [`SecretFile::try_from`] does.
    fn from_str(text: &str) -> Result<SecretFile, ParseError> {
        SecretFile::try_from(Path::new(text))
    }
}

impl fmt::Display for SecretFile {
    /// Writes the file's `/`-separated path in the locket's directory, which is the associated
    /// data it is sealed with.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (secrets, suffix) = (SecretFile::SECRETS, SecretFile::SUFFIX);
        match self {
            SecretFile::Module { module, part, name } => {
                write!(f, "modules/{module}/{part}/{secrets}/{name}{suffix}")
            }
            SecretFile::User { user, name } => write!(f, "users/{user}/{secrets}/{name}{suffix}"),
            SecretFile::Token { vendor } => {
                write!(f, "accounts/{vendor}/{}{suffix}", SecretFile::TOKEN)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::path::Path;

    use schema::ParseError;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn a_sealed_file_at_no_owner_is_refused() {
        for path in [
            "users/alice/home/.netrc.secret",
            "modules/mail/secrets/resend-key.secret",
            "accounts/cloudflare/key.secret",
        ] {
            assert_matches!(
                SecretFile::try_from(Path::new(path)),
                Err(ParseError { .. })
            );
        }
        for path in SEALED
            .into_iter()
            .chain(["accounts/cloudflare/token.secret"])
        {
            let file = SecretFile::try_from(Path::new(path)).expect("a sealed file");
            assert_eq!(file.to_string(), path);
        }
    }

    #[test]
    fn secret_and_user_names_follow_their_grammar() {
        for name in ["resend-key", "0.key", "a_b"] {
            assert_eq!(
                name.parse::<SecretName>()
                    .expect("a secret's name")
                    .as_str(),
                name
            );
        }
        for refused in ["", ".key", "-key", "Key", "a/b"] {
            assert_matches!(refused.parse::<SecretName>(), Err(ParseError { .. }));
        }
        let longest = "a".repeat(32);
        for name in ["alice", "_build", "a-1", longest.as_str()] {
            assert_eq!(
                name.parse::<UserName>().expect("a user's name").as_str(),
                name
            );
        }
        let long = "a".repeat(33);
        for refused in ["", "Alice", "1alice", "a.b", long.as_str()] {
            assert_matches!(refused.parse::<UserName>(), Err(ParseError { .. }));
        }
    }
}
