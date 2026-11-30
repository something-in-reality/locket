//! [`Secret`]: a secret sealed under the root at its source, a file in a `home/` tree or a
//! provider's token. `belmont secret` writes one with [`Secret::write`];
//! [`Declaration::open`](crate::Declaration::open) opens each one a host reads to rekey it for
//! that host, and [`Declaration::accounts`](crate::Declaration::accounts) opens each provider's
//! token.

use std::fmt;
use std::path::{Component, Path};
use std::str::FromStr;

use identity::{Format as _, Name, Root, Sealed, Seed, UserName};
use nix::FileSystemObject;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::host::Class;
use crate::manifest::CLUSTERS;
use crate::tree::{self, RootName};

/// The suffix that marks a sealed source, which comes off its path below a home.
pub(crate) const SUFFIX: &str = ".secret";

/// The grammar of a secret's source, as a refusal names it.
const GRAMMAR: &str = "a sealed managed file, \
     `hosts/<default|darwin|nixos>/…/home/…/<file>.secret`, \
     `modules/<bundle>/…/home/…/<file>.secret` or `users/<user>/…/home/…/<file>.secret`, or a \
     provider's token, `clusters/<cluster>/providers/<provider>/token.secret`";

/// The directory of a cluster's providers, within the cluster's.
pub(crate) const PROVIDERS: &str = "providers";

/// A provider's sealed token, within the provider's directory.
pub(crate) const TOKEN: &str = "token.secret";

/// The stem of an account's own settings file, within the account's directory.
pub(crate) const DEFAULT: &str = "default";

/// Returns the name a sealed file takes below a home: `name` less `.secret`, when `name` ends in
/// `.secret` after at least one character.
pub(crate) fn sealed_stem(name: &str) -> Option<&str> {
    name.strip_suffix(SUFFIX).filter(|stem| !stem.is_empty())
}

/// A secret: the infra-relative path of a sealed file in a `home/` tree below
/// `hosts/<default|darwin|nixos>`, `modules/<bundle>` or `users/<user>`, or of a provider's
/// token, `clusters/<cluster>/providers/<provider>/token.secret`.
///
/// `TryFrom<&Path>` and `FromStr` parse the path: plain names joined by `/`, and either a
/// directory of `hosts/`, `modules/` or `users/` with a `home/` tree below it, or a cluster's
/// `providers/` directory with a provider's directory and its `token.secret` below it; and a file
/// named with the `.secret` suffix. The file holds the secret sealed under the root with the path
/// as associated data. A host reads the first kind; `belmont apply` alone opens the second.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
/// use lock::Secret;
///
/// let workdir = tempfile::tempdir()?;
/// let secret: Secret = "users/dyl/home/.netrc.secret".parse()?;
/// secret.write(&Seed::<Root>::generate(), workdir.path(), b"machine example.com")?;
/// assert!(workdir.path().join("users/dyl/home/.netrc.secret").is_file());
/// assert!("users/dyl/.netrc.secret".parse::<Secret>().is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    /// Seals `plaintext` under `root`, with the secret's path as associated data, into the
    /// secret's file below `workdir`, the infra directory.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the file or its directories fail to write.
    pub fn write(
        &self,
        root: &Seed<Root>,
        workdir: impl AsRef<Path>,
        plaintext: &[u8],
    ) -> Result<()> {
        let sealed = root.seal(&[self.0.as_bytes()], plaintext);
        let path = workdir.as_ref().join(&self.0);
        if let Some(parent) = path.parent() {
            fs_err::create_dir_all(parent)?;
        }
        fs_err::write(path, sealed.encode())?;
        Ok(())
    }

    /// Returns the token of `provider` in the cluster `cluster`,
    /// `clusters/<cluster>/providers/<provider>/token.secret`.
    pub(crate) fn token(cluster: &Name, provider: impl fmt::Display) -> Self {
        Secret(format!(
            "{CLUSTERS}/{cluster}/{PROVIDERS}/{provider}/{TOKEN}"
        ))
    }

    /// Opens the secret's file within `infra`, the infra directory, under `root`, with its path
    /// as associated data.
    pub(crate) fn open(
        &self,
        root: &Seed<Root>,
        infra: &FileSystemObject,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let path = Path::new(&self.0);
        let Some(FileSystemObject::Regular { contents, .. }) = tree::within(infra, path) else {
            return Err(Error::declared(format!(
                "expected the secret {path}, found none; seal it with `belmont secret {path}`",
                path = self.0
            )));
        };
        let sealed = Sealed::decode(contents).map_err(|source| Error::Sealed {
            path: path.to_owned(),
            source,
        })?;
        root.open(&[self.0.as_bytes()], &sealed).map_err(|_| {
            Error::declared(format!(
                "expected {} sealed under this root for its path, found bytes that fail to open; \
                 seal it again with `belmont secret`",
                path.display()
            ))
        })
    }
}

impl TryFrom<&Path> for Secret {
    type Error = Error;

    /// Parses a secret's source.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the path breaks the grammar: a component other than a plain UTF-8
    /// name, a root other than `hosts/`, `modules/` and `users/`, a directory name its root
    /// refuses, no `home/` tree below it, or a file name without the `.secret` suffix.
    fn try_from(source: &Path) -> Result<Self> {
        let refused = || Error::value(GRAMMAR, source.display().to_string());
        let names = source
            .components()
            .map(|component| match component {
                Component::Normal(name) => name.to_str(),
                Component::Prefix(_)
                | Component::RootDir
                | Component::CurDir
                | Component::ParentDir => None,
            })
            .collect::<Option<Vec<&str>>>()
            .ok_or_else(refused)?;
        if let [CLUSTERS, cluster, PROVIDERS, provider, file] = names.as_slice() {
            let named = [cluster, provider]
                .iter()
                .all(|name| name.parse::<Name>().is_ok());
            return if named && *file == TOKEN {
                Ok(Secret(names.join("/")))
            } else {
                Err(refused())
            };
        }
        let [top, import, below @ .., file] = names.as_slice() else {
            return Err(refused());
        };
        let named = match top.parse::<tree::Root>().map_err(|_| refused())? {
            tree::Root::Hosts => {
                [tree::DEFAULT, Class::Darwin.as_str(), Class::Nixos.as_str()].contains(import)
            }
            tree::Root::Modules => RootName::try_from((*import).to_owned()).is_ok(),
            tree::Root::Users => import.parse::<UserName>().is_ok(),
        };
        let in_tree = below.contains(&tree::HOME);
        if named && in_tree && sealed_stem(file).is_some() {
            Ok(Secret(names.join("/")))
        } else {
            Err(refused())
        }
    }
}

impl FromStr for Secret {
    type Err = Error;

    /// Parses a secret's source, as [`Secret::try_from`] does.
    fn from_str(source: &str) -> Result<Self> {
        Secret::try_from(Path::new(source))
    }
}

impl fmt::Display for Secret {
    /// Writes the source path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_is_a_sealed_file_inside_an_imports_tree() {
        for source in [
            "users/dyl/home/.netrc.secret",
            "hosts/default/home/.config/token.secret",
            "hosts/nixos/dev/home/.config/token.secret",
            "modules/shell/zsh/home/.netrc.secret",
            "users/_build/home/key.secret",
            "clusters/012/providers/google/token.secret",
        ] {
            let secret: Secret = source.parse().expect(source);
            assert_eq!(secret.to_string(), source);
        }
        for source in [
            "users/dyl/home/.netrc",
            "users/dyl/home/.secret",
            "users/dyl/.netrc.secret",
            "clusters/dev/home/.netrc.secret",
            "users/Dyl/home/.netrc.secret",
            "modules/a_b/home/token.secret",
            "modules/base/root/token.secret",
            "hosts/linux/home/token.secret",
            "settings/base/home/token.secret",
            "programs/shell/home/token.secret",
            "features/shell/home/token.secret",
            "/users/dyl/home/.netrc.secret",
            "users/dyl/home/../home/.netrc.secret",
            "./users/dyl/home/.netrc.secret",
            "clusters/dev/root/token.secret",
            "clusters/dev/providers/google/012.secret",
            "clusters/dev/providers/google/token.toml",
            "clusters/dev/providers/Google/token.secret",
            "clusters/dev/providers/google/012/token.secret",
            "clusters/dev/providers/token.secret",
            "clusters/dev/accounts/google/token.secret",
        ] {
            let refusal = source.parse::<Secret>().expect_err(source);
            assert!(
                matches!(refusal, Error::Value { .. }),
                "{source}: {refusal}"
            );
        }
    }
}
