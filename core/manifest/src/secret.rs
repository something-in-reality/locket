//! A sealed file in the locket's directory: its name, its user, and its path.

use std::fmt;
use std::path::{Component as PathComponent, Path};
use std::str::FromStr;

use schema::{Name, ParseError, UserName};
use serde_with::{DeserializeFromStr, SerializeDisplay};

/// A secret's name: lowercase letters, digits, dots, dashes and underscores, beginning with a
/// letter or a digit.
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

/// A sealed file in the locket's directory, sealed under the locket's key with its path in the
/// directory as associated data.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub enum SecretFile {
    /// `modules/<module>/<part>/secrets/<name>.secret`: a part's secret, read by each host that is
    /// the part.
    Module {
        module: Name,
        part: Name,
        name: SecretName,
    },
    /// `users/<user>/secrets/<name>.secret`: a user's secret, read by each host of the user.
    User { user: UserName, name: SecretName },
    /// `accounts/<vendor>/token.secret`: a vendor's token, sealed to the component of the vendor's
    /// name on the host that runs it.
    Token { vendor: Name },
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

    fn from_str(text: &str) -> Result<SecretFile, ParseError> {
        SecretFile::try_from(Path::new(text))
    }
}

impl fmt::Display for SecretFile {
    /// Writes the file's `/`-separated path in the locket's directory, which is the associated data
    /// it is sealed with.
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
