//! [`SecretFile`]: a sealed file in the locket's directory.

use std::fmt;
use std::str::FromStr;

use schema::ParseError;
use serde_with::{DeserializeFromStr, SerializeDisplay};

/// A sealed file, by its `/`-separated path in the locket's directory, which is the associated data that
/// it is sealed with.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct SecretFile(String);

impl SecretFile {
    /// The ending of a sealed file's name, which the opened file is without.
    pub const SUFFIX: &'static str = ".secret";
}

impl FromStr for SecretFile {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<SecretFile, ParseError> {
        let mut names = text.split('/');
        let plain = names.all(|name| !["", ".", "..", SecretFile::SUFFIX].contains(&name));
        if plain && text.ends_with(SecretFile::SUFFIX) {
            Ok(SecretFile(text.to_owned()))
        } else {
            Err(ParseError::new(
                "path of a sealed file: a path in the locket's directory that ends in `.secret`",
                text,
            ))
        }
    }
}

impl fmt::Display for SecretFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::SecretFile;

    #[test]
    fn a_sealed_file_is_in_the_directory_and_ends_in_secret() {
        for path in [
            "modules/mail/root/run/secrets/key.secret",
            "users/user/home/.config/nix/nix.conf.secret",
        ] {
            let file: SecretFile = path.parse().expect("a sealed file's path");
            assert_eq!(file.to_string(), path);
        }
        for path in [
            "key",
            "/etc/key.secret",
            "../key.secret",
            "./key.secret",
            "a//key.secret",
            "a/.secret",
        ] {
            assert!(path.parse::<SecretFile>().is_err(), "{path}");
        }
    }
}
