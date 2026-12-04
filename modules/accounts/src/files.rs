//! [`Files`]: the account files of `accounts/`, each a TOML table by its provider and name.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use identity::Name;
use nix::FileSystemObject;

use crate::error::Error;

/// The file of a provider's one sealed token.
pub(crate) const TOKEN: &str = "token.secret";

/// The suffix of an account's file.
const ACCOUNT: &str = ".toml";

/// The account files of `accounts/`, each a TOML table by its provider's name and its own.
#[derive(Debug, Clone, Default)]
pub(crate) struct Files(BTreeMap<(String, String), toml::Table>);

impl Files {
    /// Reads the files of `directory`, `accounts/` as the declaration holds it: each provider's
    /// directory holds its token, [`TOKEN`], and its accounts, each one file, `<account>.toml`,
    /// whose name is lower-case DNS labels joined by dots.
    ///
    /// # Errors
    ///
    /// [`Error::Layout`] for anything else, and [`Error::File`] for a file that is no TOML.
    pub(crate) fn read(directory: &FileSystemObject) -> Result<Files, Error> {
        let refused = |path: PathBuf| Error::Layout { path };
        let FileSystemObject::Directory(providers) = directory else {
            return Err(refused(PathBuf::new()));
        };
        let mut files = BTreeMap::new();
        for (provider, object) in providers {
            let path = Path::new(provider);
            let (Some(provider), FileSystemObject::Directory(entries)) =
                (provider.to_str(), object)
            else {
                return Err(refused(path.to_owned()));
            };
            let named = crate::accounts::provider(provider).ok_or_else(|| Error::Provider {
                provider: provider.to_owned(),
            })?;
            for (name, object) in entries {
                let path = path.join(name);
                let name = name.to_str().ok_or_else(|| refused(path.clone()))?;
                let FileSystemObject::Regular { contents, .. } = object else {
                    return Err(refused(path));
                };
                if name == TOKEN {
                    continue;
                }
                let account = name
                    .strip_suffix(ACCOUNT)
                    .filter(|account| {
                        account
                            .split('.')
                            .all(|label| label.parse::<Name>().is_ok())
                    })
                    .ok_or_else(|| refused(path.clone()))?;
                let text = std::str::from_utf8(contents).map_err(|_| refused(path.clone()))?;
                let table = text
                    .parse()
                    .map_err(|source: toml::de::Error| Error::File {
                        provider: named,
                        account: account.to_owned(),
                        source: Box::new(source),
                    })?;
                files.insert((provider.to_owned(), account.to_owned()), table);
            }
        }
        Ok(Files(files))
    }

    /// Returns each account of `provider`, by name, with its file.
    pub(crate) fn of<'a>(
        &'a self,
        provider: &'a str,
    ) -> impl Iterator<Item = (&'a str, &'a toml::Table)> + 'a {
        (self.0.iter())
            .filter(move |((name, _), _)| name == provider)
            .map(|((_, account), table)| (account.as_str(), table))
    }

    /// Returns every account, by its provider's name and its own, with its file.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str, &toml::Table)> {
        (self.0.iter())
            .map(|((provider, account), table)| (provider.as_str(), account.as_str(), table))
    }
}

#[cfg(test)]
impl FromIterator<(String, String, toml::Table)> for Files {
    /// Holds each `(<provider>, <account>, <file>)`.
    fn from_iter<I: IntoIterator<Item = (String, String, toml::Table)>>(files: I) -> Self {
        Files(
            (files.into_iter())
                .map(|(provider, account, table)| ((provider, account), table))
                .collect(),
        )
    }
}
