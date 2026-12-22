//! The secrets each host reads, and where each is placed on the host.
//!
//! A host reads each of its `locket.secrets` and `locket.derivedSecrets`. A secret of
//! `locket.secrets` is a sealed file: with no owner, the file of a part that the host is,
//! `modules/<module>/<part>/secrets/<name>.secret`; with an owner, the owner's own file,
//! `users/<owner>/secrets/<name>.secret`, or otherwise a part's file with that name. A secret of
//! `locket.derivedSecrets` is the host's secret of its name, which the key derives
//! ([`Seed::password`]). The component on the host that places sealed files (`placer`) places each
//! secret at the path below the host's secrets directory that the host's evaluation names. A
//! host's files are one item of that component, sealed to the host ([`Secrets`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{Locket, Seed};
use schema::nix::Switch;
use schema::secrets::Secrets;
use schema::{Event as _, Name};
use zeroize::Zeroizing;

use crate::{Error, Host, Manifest, Need, Sealed, SecretFile, SecretName, UserName, declare};

/// A secret that a host reads, and where the component that places it places it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Secret {
    /// The host.
    pub host: Name,
    /// Where the secret's value comes from.
    pub source: Source,
    /// The component on the host that places the secret.
    pub component: Name,
    /// The path below the host's secrets directory, as the host's evaluation names it.
    pub path: String,
}

/// Where the value of a secret that a host reads comes from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// The sealed file that contains it, which the command opens with the key.
    Sealed(SecretFile),
    /// The key, which derives the host's secret of this name ([`Seed::password`]).
    Derived(SecretName),
}

/// The sealed files of a host, and the component on the host that places them, to which they
/// are sealed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placed {
    /// The component that places the files.
    pub(crate) component: Name,
    /// The files, and the token files kept fresh.
    pub(crate) secrets: Secrets,
}

impl Placed {
    /// Returns no files, placed by `component`.
    pub(crate) fn new(component: Name) -> Placed {
        Placed {
            component,
            secrets: Secrets::default(),
        }
    }
}

/// A message about the files for a person to read. A note does not affect the declaration.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Note {
    /// Neither the owner of a secret that a host reads nor any part has a file for it.
    Unsealed {
        /// The host.
        host: Name,
        /// The user.
        user: UserName,
        /// The secret.
        secret: SecretName,
    },
    /// No host reads the sealed file.
    Unread(SecretFile),
}

impl fmt::Display for Note {
    /// Writes the note as text for a person.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Note::Unsealed { host, user, secret } => write!(
                f,
                "secret `{secret}` of user `{user}` on `{host}` not found; run \
                 `locket seal users/{user}/secrets/{secret}.secret`"
            ),
            Note::Unread(file) => write!(f, "secret `{file}` is not read by any host"),
        }
    }
}

impl Manifest<'_> {
    /// Returns each secret that each host of `locket` in `files` reads, as `printed` contains it,
    /// placed by the component of `release` on the host that places sealed files: each sealed
    /// file, then each derived secret. Also returns a note for each owned secret that no file
    /// contains and for each file that no host of any locket in `files` reads.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unsealed`] for a secret with no owner that no part of the host contains,
    /// [`Error::SealedTwice`] for a secret contained in more than one of the files it may be read
    /// from, and [`Error::Unswitched`] for a host that reads secrets but does not run exactly one
    /// component that switches it, which places them.
    pub fn secrets(&self) -> Result<(Vec<Secret>, Vec<Note>), Error> {
        let Manifest {
            files,
            locket,
            release,
            printed,
            ..
        } = *self;
        let evaluations = declare::evaluations(locket, printed);
        let placed = declare::placements(locket, release);
        let mut secrets = Vec::new();
        let mut notes = Vec::new();
        for (name, host) in &locket.hosts {
            let Some(evaluation) = evaluations.get(name) else {
                continue;
            };
            let mut read = Vec::new();
            for (secret, Sealed { owner, path }) in &evaluation.secrets {
                let sources = sources(&files.sealed, host, secret, owner.as_ref());
                let file = match sources[..] {
                    [] => None,
                    [file] => Some(file.clone()),
                    _ => {
                        return Err(Error::SealedTwice {
                            host: name.clone(),
                            secret: secret.clone(),
                            files: sources.into_iter().cloned().collect(),
                        });
                    }
                };
                match (file, owner) {
                    (Some(file), _) => read.push((Source::Sealed(file), path.clone())),
                    (None, None) => {
                        return Err(Error::Unsealed {
                            host: name.clone(),
                            secret: secret.clone(),
                        });
                    }
                    (None, Some(user)) => notes.push(Note::Unsealed {
                        host: name.clone(),
                        user: user.clone(),
                        secret: secret.clone(),
                    }),
                }
            }
            read.extend(
                (evaluation.derived.iter()).map(|(secret, Sealed { path, .. })| {
                    (Source::Derived(secret.clone()), path.clone())
                }),
            );
            if read.is_empty() {
                continue;
            }
            let placer =
                declare::placer(release, &placed, &Switch::TOPIC, name).ok_or_else(|| {
                    Error::Unswitched {
                        host: name.clone(),
                        need: Need::Secrets,
                    }
                })?;
            secrets.extend(read.into_iter().map(|(source, path)| Secret {
                host: name.clone(),
                source,
                component: placer.clone(),
                path,
            }));
        }
        let mut read: BTreeSet<&SecretFile> = (secrets.iter())
            .filter_map(|secret| match &secret.source {
                Source::Sealed(file) => Some(file),
                Source::Derived(_) => None,
            })
            .collect();
        for other in files
            .lockets
            .values()
            .filter(|other| other.name != locket.name)
        {
            for (name, host) in &other.hosts {
                if let Some(evaluation) = printed.host(&other.name, name) {
                    read.extend(reads(&files.sealed, host, &evaluation.secrets));
                }
            }
        }
        notes.extend(
            files
                .sealed
                .iter()
                .filter(|file| !matches!(file, SecretFile::Token { .. }) && !read.contains(file))
                .map(|file| Note::Unread(file.clone())),
        );
        Ok((secrets, notes))
    }
}

/// Returns each file in `sealed` that the host declared as `host`, which reads `read`, may read
/// ([`sources`]).
fn reads<'a>(
    sealed: &'a BTreeSet<SecretFile>,
    host: &'a Host,
    read: &'a BTreeMap<SecretName, Sealed>,
) -> impl Iterator<Item = &'a SecretFile> {
    (read.iter()).flat_map(move |(secret, Sealed { owner, .. })| {
        sources(sealed, host, secret, owner.as_ref())
    })
}

/// Returns the files in `sealed` that `secret`, owned by `owner`, may be read from on the host
/// declared as `host`: the owner's own file where it exists, and otherwise each file of that name
/// of a part that the host is.
fn sources<'a>(
    sealed: &'a BTreeSet<SecretFile>,
    host: &Host,
    secret: &SecretName,
    owner: Option<&UserName>,
) -> Vec<&'a SecretFile> {
    let own = |file: &&SecretFile| match file {
        SecretFile::User { user, name } => owner == Some(user) && name == secret,
        SecretFile::Module { .. } | SecretFile::Token { .. } => false,
    };
    if let Some(own) = sealed.iter().find(own) {
        return vec![own];
    }
    let part = |file: &&SecretFile| match file {
        SecretFile::Module { module, part, name } => {
            name == secret && host.modules.iter().any(|entry| entry.takes(module, part))
        }
        SecretFile::User { .. } | SecretFile::Token { .. } => false,
    };
    sealed.iter().filter(part).collect()
}

/// Returns the files of each host that `secrets` lists, by host: each sealed file whose value
/// `opened` contains, and each derived secret as the host's seed, a child of the locket's seed
/// `locket`, derives it, at its path, with the component that places it.
pub(crate) fn placed(
    secrets: &[Secret],
    opened: &BTreeMap<SecretFile, Zeroizing<Vec<u8>>>,
    locket: &Seed<Locket>,
) -> BTreeMap<Name, Placed> {
    let mut placed: BTreeMap<Name, Placed> = BTreeMap::new();
    for secret in secrets {
        let value = match &secret.source {
            Source::Sealed(file) => match opened.get(file) {
                Some(value) => value.to_vec(),
                None => continue,
            },
            Source::Derived(name) => {
                let derived = locket.child(&secret.host).password(name.as_str());
                derived.as_bytes().to_vec()
            }
        };
        let host = (placed.entry(secret.host.clone()))
            .or_insert_with(|| Placed::new(secret.component.clone()));
        let files = &mut host.secrets.files;
        files.insert(secret.path.clone(), value);
    }
    placed
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeMap;

    use schema::Name;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn an_unowned_secret_is_stored_by_a_part_of_the_host() {
        let mut fixture = Fixture::new();
        let sync = "modules/base/host/secrets/sync-key.secret"
            .parse()
            .expect("a sealed file");
        fixture.files.sealed.remove(&sync);
        let sync: SecretName = "sync-key".parse().expect("a secret's name");
        assert_matches!(
            fixture.declare(),
            Err(Error::Unsealed { host, secret }) if host == MAC && secret == sync
        );
    }

    #[test]
    fn an_owned_secret_prefers_the_owners_file() {
        let mut fixture = Fixture::new();
        let file = |path: &str| path.parse::<SecretFile>().expect("a sealed file");
        let (own, part) = (
            file("users/alice/secrets/token.secret"),
            file("modules/mail/server/secrets/token.secret"),
        );
        let read = |fixture: &Fixture| {
            let (secrets, _) = fixture.manifest().secrets().expect("the secrets");
            let token = |secret: &Secret| secret.host == EXETER && secret.path == "alice/token";
            secrets.into_iter().find(token).map(|secret| secret.source)
        };
        fixture.files.sealed.insert(part.clone());
        assert_eq!(read(&fixture), Some(Source::Sealed(own.clone())));
        fixture.files.sealed.remove(&own);
        assert_eq!(read(&fixture), Some(Source::Sealed(part)));
    }

    #[test]
    fn a_secret_stored_by_two_parts_is_refused() {
        let mut fixture = Fixture::new();
        let file = |path: &str| path.parse::<SecretFile>().expect("a sealed file");
        let base = file("modules/base/host/secrets/resend-key.secret");
        fixture.files.sealed.insert(base.clone());
        let resend: SecretName = "resend-key".parse().expect("a secret's name");
        let files = [base, file("modules/mail/server/secrets/resend-key.secret")];
        assert_matches!(
            fixture.declare(),
            Err(Error::SealedTwice { host, secret, files: twice })
                if host == EXETER && secret == resend && twice == files
        );
    }

    #[test]
    fn a_host_with_secrets_needs_one_component_that_switches_it() {
        let mut fixture = Fixture::new();
        let nixos = fixture.release.remove(&NIXOS).expect("nixos");
        let unswitched = |declared| matches!(declared, Err(Error::Unswitched { host, need: Need::Secrets }) if host == EXETER);
        assert!(unswitched(fixture.declare()));
        let mut fixture = Fixture::new();
        fixture.release.insert(Name::from_static("switcher"), nixos);
        assert!(unswitched(fixture.declare()));
    }

    #[test]
    fn an_unread_or_missing_secret_is_noted() {
        let mut fixture = Fixture::new();
        let file = |path: &str| path.parse::<SecretFile>().expect("a sealed file");
        let unread = file("modules/web/site/secrets/unused.secret");
        fixture
            .files
            .sealed
            .remove(&file("users/alice/secrets/token.secret"));
        fixture.files.sealed.insert(unread.clone());
        let declared = fixture.declare().expect("the fixture's declaration");
        let unsealed = |host| Note::Unsealed {
            host,
            user: "alice".parse().expect("a user's name"),
            secret: "token".parse().expect("a secret's name"),
        };
        let notes = [unsealed(EXETER), unsealed(MAC), Note::Unread(unread)];
        assert_eq!(declared.notes, notes);
    }

    #[test]
    fn an_accounts_token_reaches_no_host() {
        let mut fixture = Fixture::new();
        let token: SecretFile = "accounts/cloudflare/token.secret"
            .parse()
            .expect("a token's file");
        fixture.files.sealed.insert(token);
        let (secrets, _) = fixture.manifest().secrets().expect("the secrets");
        let tokens = secrets
            .iter()
            .filter(|secret| matches!(secret.source, Source::Sealed(SecretFile::Token { .. })));
        assert_eq!(tokens.count(), 0);
        let declaration = fixture.declaration();
        let mut components = declaration.components.values();
        assert!(components.all(|component| {
            !component
                .instance
                .settings
                .contains_key(schema::setting::TOKEN)
        }));
        let tokens = BTreeMap::from([
            (CLOUDFLARE, "cloudflare-token".to_owned()),
            (Name::from_static("github"), "github-token".to_owned()),
        ]);
        let locket = &fixture.files.lockets[&FIXTURE];
        let run = command(locket, &fixture.release, &tokens).expect("the command's");
        let tokened = run.iter().filter(|(_, component)| {
            component
                .instance
                .settings
                .contains_key(schema::setting::TOKEN)
        });
        assert_eq!(
            tokened.map(|(name, _)| name).collect::<Vec<_>>(),
            [&CLOUDFLARE]
        );
    }
}
