//! [`Secret`], a secret sealed under the root seed at its source.

use std::fmt;
use std::path::{Component, Path};
use std::str::FromStr;

use identity::{Format as _, Name, Root, Sealed, Seed, UserName};
use nix::FileSystemObject;
use protocol::process::SecretName;
use provision::SERVICES;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::tree::{self, ModuleName};

/// The suffix that marks a sealed source, which comes off its path below a home.
pub(crate) const SUFFIX: &str = ".secret";

/// The grammar of a secret's source, as an error names it.
const GRAMMAR: &str = "a sealed managed file, \
     `modules/<module>/…/home/…/<file>.secret` or `users/<user>/…/home/…/<file>.secret`, a \
     module's named secret, `modules/<module>/…/secrets/<name>.secret`, or a provider's token, \
     `services/<provider>/token.secret`";

/// A provider's sealed token, within the provider's directory.
pub(crate) const TOKEN: &str = "token.secret";

/// The stem of an account's own settings file, within the account's directory.
pub(crate) const DEFAULT: &str = "default";

/// Returns the name a sealed file takes below a home: `name` less `.secret`, if `name` ends in
/// `.secret` after at least one character.
pub(crate) fn sealed_stem(name: &str) -> Option<&str> {
    name.strip_suffix(SUFFIX).filter(|stem| !stem.is_empty())
}

/// A secret: the declaration-relative path of a sealed file, in a `home/` tree below
/// `modules/<module>` or `users/<user>`, directly in a `secrets/` tree below `modules/<module>`,
/// or a provider's token, `services/<provider>/token.secret`.
///
/// The file holds the secret sealed under the root seed with the path as associated data. A host
/// reads the first two kinds; `locket apply` alone opens the third.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
/// use declaration::Secret;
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
    /// Seals `plaintext` under `root` into the secret's file below `workdir`, the declaration.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file or its directories cannot be written.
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

    /// Returns the token of `provider`, `services/<provider>/token.secret`.
    pub(crate) fn token(provider: impl fmt::Display) -> Self {
        Secret(format!("{SERVICES}/{provider}/{TOKEN}"))
    }

    /// Opens the secret's file within `infrastructure`, the declaration's tree, under `root`, as
    /// [`Secret::read`] does.
    pub(crate) fn open(
        &self,
        root: &Seed<Root>,
        infrastructure: &FileSystemObject,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let path = Path::new(&self.0);
        let Some(FileSystemObject::Regular { contents, .. }) = tree::within(infrastructure, path)
        else {
            return Err(Error::declared(format!(
                "secret `{path}` not found; seal it with `locket seal {path}`",
                path = self.0
            )));
        };
        self.unseal(root, contents)
    }

    /// Opens the secret's file below `workdir`, the declaration's directory on disk, under
    /// `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, [`Error::Sealed`] if it holds no sealed value, and
    /// [`Error::Declared`] if `root` does not open it.
    pub fn read(&self, root: &Seed<Root>, workdir: impl AsRef<Path>) -> Result<Zeroizing<Vec<u8>>> {
        let contents = fs_err::read(workdir.as_ref().join(&self.0))?;
        self.unseal(root, &contents)
    }

    /// Opens `contents`, the secret's sealed file, under `root`.
    ///
    /// A file `root` does not open was sealed under another root seed; the error names `root`'s
    /// file.
    fn unseal(&self, root: &Seed<Root>, contents: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let path = Path::new(&self.0);
        let sealed = Sealed::decode(contents).map_err(|source| Error::Sealed {
            path: path.to_owned(),
            source,
        })?;
        root.open(&[self.0.as_bytes()], &sealed).map_err(|_| {
            let seed = match root.path() {
                Some(seed) => format!("the root seed at `{}`", seed.display()),
                None => String::from("this root seed"),
            };
            Error::declared(format!(
                "failed to open secret `{}` with {seed}; pass the seed it was sealed under with \
                 `--seed` or `LOCKET_SEED`",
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
    /// [`Error::Value`] if the path is not a secret's source.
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
        if let [SERVICES, provider, file] = names.as_slice() {
            return if provider.parse::<Name>().is_ok() && *file == TOKEN {
                Ok(Secret(names.join("/")))
            } else {
                Err(refused())
            };
        }
        let [top, import, below @ .., file] = names.as_slice() else {
            return Err(refused());
        };
        let root = top.parse::<tree::Root>().map_err(|_| refused())?;
        let named = match root {
            tree::Root::Modules => ModuleName::try_from((*import).to_owned()).is_ok(),
            tree::Root::Users => import.parse::<UserName>().is_ok(),
        };
        let first = below
            .iter()
            .position(|name| *name == tree::HOME || *name == tree::SECRETS);
        let placed = match first {
            Some(at) if below[at] == tree::HOME => sealed_stem(file).is_some(),
            Some(at) => {
                root == tree::Root::Modules
                    && at + 1 == below.len()
                    && sealed_stem(file).is_some_and(|stem| stem.parse::<SecretName>().is_ok())
            }
            None => false,
        };
        if named && placed {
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

    // A secret sealed under another root seed is refused naming the seed it was opened under,
    // and the refusal asks for the seed it was sealed under, never for sealing it again.
    #[test]
    fn a_secret_of_another_seed_names_the_seed_it_fails_under() {
        let directory = tempfile::tempdir().expect("a directory");
        let seed = directory.path().join("seed");
        fs_err::write(&seed, "07".repeat(32)).expect("the seed");
        let root = Seed::<Root>::read(&seed).expect("the root seed");
        let secret = Secret::token("cloudflare");
        let infrastructure = directory.path().join("infrastructure");
        secret
            .write(&Seed::<Root>::generate(), &infrastructure, b"token")
            .expect("sealed under another seed");
        let tree = tree::directory(&infrastructure).expect("the tree");
        let refusal = secret
            .open(&root, &tree)
            .expect_err("another seed")
            .to_string();
        assert!(
            refusal.contains(&format!("the root seed at `{}`", seed.display())),
            "{refusal}"
        );
        assert!(
            refusal.contains("the seed it was sealed under"),
            "{refusal}"
        );
        assert!(!refusal.contains("locket seal"), "{refusal}");
    }

    #[test]
    fn source_is_a_sealed_file_inside_an_imports_tree() {
        for source in [
            "users/dyl/home/.netrc.secret",
            "modules/default/home/.config/token.secret",
            "modules/shell/zsh/home/.netrc.secret",
            "users/_build/home/key.secret",
            "modules/mail/secrets/relay-key.secret",
            "modules/shell/zsh/secrets/history-key.secret",
            "modules/mail/home/secrets/relay-key.secret",
            "services/cloudflare/token.secret",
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
            "hosts/default/home/token.secret",
            "settings/base/home/token.secret",
            "programs/shell/home/token.secret",
            "features/shell/home/token.secret",
            "/users/dyl/home/.netrc.secret",
            "users/dyl/home/../home/.netrc.secret",
            "./users/dyl/home/.netrc.secret",
            "clusters/dev/root/token.secret",
            "services/cloudflare/012.secret",
            "services/cloudflare/token.toml",
            "services/Cloudflare/token.secret",
            "services/cloudflare/012/token.secret",
            "services/token.secret",
            "providers/cloudflare/token.secret",
            "accounts/google/token.secret",
            "users/dyl/secrets/relay-key.secret",
            "modules/mail/secrets/keys/relay-key.secret",
            "modules/mail/secrets/home.secret",
            "modules/mail/secrets/Relay.secret",
            "modules/mail/secrets/relay-key",
        ] {
            let refusal = source.parse::<Secret>().expect_err(source);
            assert!(
                matches!(refusal, Error::Value { .. }),
                "{source}: {refusal}"
            );
        }
    }
}
