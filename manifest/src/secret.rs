//! A sealed file of the locket's directory: its name, its user, and its path.

use std::fmt;
use std::path::{Component as PathComponent, Path};
use std::str::FromStr;

use schema::Name;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::Error;

/// A secret's name: lowercase letters, digits, dots, dashes and underscores, beginning with a
/// letter or a digit. It is its file's stem and the name its host places it by.
///
/// # Examples
///
/// ```
/// use locket_manifest::SecretName;
///
/// let name: SecretName = "resend-key".parse()?;
/// assert_eq!(name.as_str(), "resend-key");
/// assert!("../resend-key".parse::<SecretName>().is_err());
/// assert!(".resend-key".parse::<SecretName>().is_err());
/// # Ok::<(), locket_manifest::Error>(())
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
    type Err = Error;

    /// Parses a secret's name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Grammar`] where the text is not a secret's name.
    fn from_str(text: &str) -> Result<SecretName, Error> {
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
            Err(Error::Grammar(format!(
                "invalid secret name `{text}`: expected lowercase letters, digits, dots, dashes \
                 and underscores, from a letter or a digit"
            )))
        }
    }
}

impl fmt::Display for SecretName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A user of a host: lowercase letters, digits, underscores and dashes, beginning with a letter or
/// an underscore, at most 32 characters, as `useradd` takes one.
///
/// # Examples
///
/// ```
/// use locket_manifest::UserName;
///
/// assert_eq!("dyl".parse::<UserName>()?.as_str(), "dyl");
/// assert!("_build".parse::<UserName>().is_ok());
/// assert!("Dyl".parse::<UserName>().is_err());
/// # Ok::<(), locket_manifest::Error>(())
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
    type Err = Error;

    /// Parses a user's name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Grammar`] where the text is not a user's name.
    fn from_str(text: &str) -> Result<UserName, Error> {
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
            Err(Error::Grammar(format!(
                "invalid user name `{text}`: expected lowercase letters, digits, underscores and \
                 dashes, from a letter or an underscore, at most 32 characters"
            )))
        }
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A sealed file of the locket's directory, sealed under the locket's key with its path in the
/// directory as associated data.
///
/// # Examples
///
/// ```
/// use locket_manifest::SecretFile;
///
/// let file: SecretFile = "modules/mail-server/stalwart/secrets/resend-key.secret".parse()?;
/// assert_eq!(file.to_string(), "modules/mail-server/stalwart/secrets/resend-key.secret");
/// assert!("users/dyl/home/.netrc.secret".parse::<SecretFile>().is_err());
/// # Ok::<(), locket_manifest::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub enum SecretFile {
    /// `modules/<module>/<part>/secrets/<name>.secret`: a part's, which a host that is the part
    /// reads.
    Module {
        /// The module.
        module: Name,
        /// The part that holds it.
        part: Name,
        /// The secret.
        name: SecretName,
    },
    /// `users/<user>/secrets/<name>.secret`: a user's, which a host of the user reads.
    User {
        /// The user.
        user: UserName,
        /// The secret.
        name: SecretName,
    },
    /// `accounts/<vendor>/token.secret`: a vendor's token, which its provider reads in the
    /// command alone.
    Token {
        /// The vendor.
        vendor: Name,
    },
}

impl SecretFile {
    /// The suffix of a sealed file.
    pub const SUFFIX: &'static str = ".secret";

    /// The directory of the secrets of a part and of a user.
    pub const SECRETS: &'static str = "secrets";

    /// The stem of a vendor's token's file.
    pub const TOKEN: &'static str = "token";
}

impl TryFrom<&Path> for SecretFile {
    type Error = Error;

    /// Parses the path of a sealed file in the locket's directory.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Grammar`] where the path is none of a part's, a user's or a vendor's
    /// sealed file.
    fn try_from(path: &Path) -> Result<SecretFile, Error> {
        let refused = || {
            Error::Grammar(format!(
                "invalid secret `{}`: expected `modules/<module>/<part>/secrets/<name>.secret`, \
                 `users/<user>/secrets/<name>.secret` or `accounts/<vendor>/token.secret`",
                path.display()
            ))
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
    type Err = Error;

    /// Parses the path of a sealed file, as [`SecretFile::try_from`] does.
    fn from_str(text: &str) -> Result<SecretFile, Error> {
        SecretFile::try_from(Path::new(text))
    }
}

impl fmt::Display for SecretFile {
    /// Writes the file's path in the locket's directory, `/`-separated: the associated data it is
    /// sealed with.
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
    use super::*;

    // A sealed file is a part's, a user's or a vendor's token; any other path is refused.
    #[test]
    fn a_sealed_file_is_a_part_s_a_user_s_or_a_vendor_s_token() {
        for path in [
            "modules/mail-server/stalwart/secrets/resend-key.secret",
            "modules/mail/smtp/secrets/mail.password_2.secret",
            "users/dyl/secrets/git-token.secret",
            "users/_build/secrets/key.secret",
            "accounts/cloudflare/token.secret",
        ] {
            let file: SecretFile = path.parse().expect(path);
            assert_eq!(file.to_string().parse(), Ok(file));
        }
        for path in [
            "secrets/cloudflare/token.secret",
            "users/dyl/home/.netrc.secret",
            "modules/mail/secrets/relay-key.secret",
            "modules/mail/stalwart/secrets/relay-key",
            "modules/mail/stalwart/secrets/.secret",
            "modules/mail/stalwart/secrets/Relay.secret",
            "modules/a_b/stalwart/secrets/relay-key.secret",
            "users/Dyl/secrets/git-token.secret",
            "/users/dyl/secrets/git-token.secret",
            "./users/dyl/secrets/git-token.secret",
            "users/dyl/../dyl/secrets/git-token.secret",
            "accounts/cloudflare/key.secret",
        ] {
            assert!(
                matches!(path.parse::<SecretFile>(), Err(Error::Grammar(_))),
                "{path}"
            );
        }
    }
}
