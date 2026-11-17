//! [`Intake`]: a secret sealed under the root at its source, a file in a placement tree or a
//! provider's token. `belmont secret` writes one with [`Intake::write`], and
//! [`Manifest::lock`](crate::Manifest::lock) opens each one a host receives to seal a copy for
//! that host.

use std::fmt;
use std::path::{Component, Path};
use std::str::FromStr;

use identity::{Name, Root, Sealed, Seed};
use nix::FileSystemObject;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::host::UserName;
use crate::manifest::CLUSTERS;
use crate::tree::{self, RootName, Tree};

/// The suffix that marks a sealed source, which comes off its destination.
pub(crate) const SUFFIX: &str = ".secret";

/// The grammar of an intake's source, as a refusal names it.
const GRAMMAR: &str = "a sealed placement, `<features|settings|users>/<name>/…/<home|root>/…/<file>.secret`, \
     or a provider's token, `clusters/<name>/providers/<provider>/token.secret`";

/// The directory below a cluster's directory that holds its providers, one directory each.
pub(crate) const PROVIDERS: &str = "providers";

/// The file of a provider's directory that holds its token's intake.
pub(crate) const TOKEN: &str = "token.secret";

/// Returns the name a sealed file's destination takes: `name` less `.secret`, when `name` ends in
/// `.secret` after at least one character.
pub(crate) fn sealed_stem(name: &str) -> Option<&str> {
    name.strip_suffix(SUFFIX).filter(|stem| !stem.is_empty())
}

/// A secret's intake: the infra-relative path of a sealed file in a placement tree,
/// `<features|settings|users>/<name>/…/<home|root>/…/<file>.secret`, or of a provider's token,
/// `clusters/<name>/providers/<provider>/token.secret`.
///
/// `TryFrom<&Path>` and `FromStr` parse the path: plain names joined by `/`, and either a
/// selection under one of the three roots with a `home/` or `root/` tree below it and a file named
/// with the `.secret` suffix, or a provider's directory and its `token.secret`. The intake's file
/// holds the secret sealed under the root with the path as associated data.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
/// use lock::Intake;
///
/// let workdir = tempfile::tempdir()?;
/// let intake: Intake = "users/dyl/home/.netrc.secret".parse()?;
/// intake.write(&Seed::<Root>::generate(), workdir.path(), b"machine example.com")?;
/// assert!(workdir.path().join("users/dyl/home/.netrc.secret").is_file());
/// assert!("users/dyl/.netrc.secret".parse::<Intake>().is_err());
/// assert!("clusters/dev/providers/cloudflare/token.secret".parse::<Intake>().is_ok());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Intake(String);

impl Intake {
    /// Seals `plaintext` under `root`, with the intake's path as associated data, into the
    /// intake's file below `workdir`, the infra directory.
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
        fs_err::write(path, sealed.to_bytes())?;
        Ok(())
    }

    /// Opens the intake's file within `infra`, the infra directory, under `root`, with its path
    /// as associated data.
    pub(crate) fn open(
        &self,
        root: &Seed<Root>,
        infra: &FileSystemObject,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let path = Path::new(&self.0);
        let Some(FileSystemObject::Regular { contents, .. }) = tree::within(infra, path) else {
            return Err(Error::declared(format!(
                "expected the intake {}, found none",
                self.0
            )));
        };
        let sealed = Sealed::try_from(contents.as_slice()).map_err(|source| Error::Sealed {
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

impl TryFrom<&Path> for Intake {
    type Error = Error;

    /// Parses an intake's source.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the path breaks the grammar: a component other than a plain UTF-8
    /// name, a root other than the three, a selection name its root refuses, no placement tree
    /// below the selection, a file name without the `.secret` suffix, or a provider's file other
    /// than its token.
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
        if let [CLUSTERS, cluster, PROVIDERS, provider, TOKEN] = names.as_slice() {
            return if cluster.parse::<Name>().is_ok() && provider.parse::<Name>().is_ok() {
                Ok(Intake(names.join("/")))
            } else {
                Err(refused())
            };
        }
        let [top, selection, below @ .., file] = names.as_slice() else {
            return Err(refused());
        };
        let selected = match top.parse::<tree::Root>().map_err(|_| refused())? {
            tree::Root::Users => UserName::try_from((*selection).to_owned()).is_ok(),
            tree::Root::Features | tree::Root::Settings => {
                RootName::try_from((*selection).to_owned()).is_ok()
            }
        };
        let placed = below.iter().any(|name| name.parse::<Tree>().is_ok());
        if selected && placed && sealed_stem(file).is_some() {
            Ok(Intake(names.join("/")))
        } else {
            Err(refused())
        }
    }
}

impl FromStr for Intake {
    type Err = Error;

    /// Parses an intake's source, as [`Intake::try_from`] does.
    fn from_str(source: &str) -> Result<Self> {
        Intake::try_from(Path::new(source))
    }
}

impl fmt::Display for Intake {
    /// Writes the source path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_is_a_sealed_file_inside_a_selections_tree() {
        for source in [
            "users/dyl/home/.netrc.secret",
            "settings/base/root/var/lib/token.secret",
            "features/shell/zsh/home/.netrc.secret",
            "users/_build/home/key.secret",
            "clusters/dev/providers/cloudflare/token.secret",
        ] {
            let intake: Intake = source.parse().expect(source);
            assert_eq!(intake.to_string(), source);
        }
        for source in [
            "users/dyl/home/.netrc",
            "users/dyl/home/.secret",
            "users/dyl/.netrc.secret",
            "clusters/dev/home/.netrc.secret",
            "users/Dyl/home/.netrc.secret",
            "settings/a_b/root/token.secret",
            "/users/dyl/home/.netrc.secret",
            "users/dyl/home/../home/.netrc.secret",
            "./users/dyl/home/.netrc.secret",
            "clusters/dev/providers/cloudflare/zones.secret",
            "clusters/Dev/providers/cloudflare/token.secret",
            "clusters/dev/providers/token.secret",
        ] {
            let refusal = source.parse::<Intake>().expect_err(source);
            assert!(
                matches!(refusal, Error::Value { .. }),
                "{source}: {refusal}"
            );
        }
    }
}
