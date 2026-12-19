//! The sealed files each host reads, and where each is placed on the host.
//!
//! A host reads each of its `locket.secrets`. A secret with no owner is the file of a part that
//! the host is, `modules/<module>/<part>/secrets/<name>.secret`. A secret with an owner is the
//! owner's own file, `users/<owner>/secrets/<name>.secret`, or otherwise a part's file with that
//! name. The component on the host that places sealed files (`placer`) places each secret at its
//! path below the host's secrets directory: the secret's name, or `<owner>/<name>` for an
//! owner's secret. A host's files are one item of that component, sealed to the host
//! ([`Secrets`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schema::nix::Switch;
use schema::secrets::Secrets;
use schema::{Event as _, Name};
use zeroize::Zeroizing;

use crate::{Error, Host, Manifest, Need, SecretFile, SecretName, UserName, declare};

/// A sealed file that a host reads, and where the component that places it places it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Secret {
    /// The host.
    pub host: Name,
    /// The file that contains the secret.
    pub file: SecretFile,
    /// The component on the host that places the secret.
    pub component: Name,
    /// The path below the host's secrets directory: the secret's name, or `<user>/<name>` for a
    /// user's secret.
    pub path: String,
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
    /// Returns each sealed file that each host of `locket` in `files` reads, as `printed` contains
    /// it, placed by the component of `release` on the host that places sealed files. Also returns
    /// a note for each owned secret that no file contains and for each file that no host of any
    /// locket in `files` reads.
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
            let mut held = Vec::new();
            for (secret, owner) in &evaluation.secrets {
                let own = owner.as_ref().map(|user| SecretFile::User {
                    user: user.clone(),
                    name: secret.clone(),
                });
                let file = match own {
                    Some(own) if files.sealed.contains(&own) => Some(own),
                    _ => part(&files.sealed, name, host, secret)?,
                };
                match (file, owner) {
                    (Some(file), None) => held.push((file, secret.to_string())),
                    (Some(file), Some(user)) => held.push((file, format!("{user}/{secret}"))),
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
            if held.is_empty() {
                continue;
            }
            let placer =
                declare::placer(release, &placed, &Switch::TOPIC, name).ok_or_else(|| {
                    Error::Unswitched {
                        host: name.clone(),
                        need: Need::Secrets,
                    }
                })?;
            secrets.extend(held.into_iter().map(|(file, path)| Secret {
                host: name.clone(),
                file,
                component: placer.clone(),
                path,
            }));
        }
        let mut read: BTreeSet<&SecretFile> = secrets.iter().map(|secret| &secret.file).collect();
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

/// Returns each file in `sealed` that the host declared as `host`, which reads `read`, may read:
/// the owner's own file for a secret, or otherwise each part's file with the secret's name.
fn reads<'a>(
    sealed: &'a BTreeSet<SecretFile>,
    host: &'a Host,
    read: &'a BTreeMap<SecretName, Option<UserName>>,
) -> impl Iterator<Item = &'a SecretFile> {
    read.iter().flat_map(move |(secret, owner)| {
        let own = sealed.iter().find(move |file| match (file, owner) {
            (SecretFile::User { user, name }, Some(owner)) => user == owner && name == secret,
            _ => false,
        });
        let parts = sealed.iter().filter(move |file| match file {
            SecretFile::Module { module, part, name } => {
                name == secret && host.modules.iter().any(|entry| entry.takes(module, part))
            }
            SecretFile::User { .. } | SecretFile::Token { .. } => false,
        });
        let read: Box<dyn Iterator<Item = &'a SecretFile> + 'a> = match own {
            Some(own) => Box::new(std::iter::once(own)),
            None => Box::new(parts),
        };
        read
    })
}

/// Returns the file in `sealed` that contains `secret` and belongs to a part that the host
/// `name`, declared as `host`, is. Returns `None` if no such file exists.
///
/// # Errors
///
/// Returns [`Error::SealedTwice`] if more than one such file exists.
fn part(
    sealed: &BTreeSet<SecretFile>,
    name: &Name,
    host: &Host,
    secret: &SecretName,
) -> Result<Option<SecretFile>, Error> {
    let held: Vec<&SecretFile> = sealed
        .iter()
        .filter(|file| match file {
            SecretFile::Module {
                module,
                part,
                name: held,
            } => held == secret && host.modules.iter().any(|entry| entry.takes(module, part)),
            SecretFile::User { .. } | SecretFile::Token { .. } => false,
        })
        .collect();
    match held[..] {
        [] => Ok(None),
        [file] => Ok(Some(file.clone())),
        _ => Err(Error::SealedTwice {
            host: name.clone(),
            secret: secret.clone(),
            files: held.into_iter().cloned().collect(),
        }),
    }
}

/// Returns the files of each host that `secrets` lists, by host: each secret whose value
/// `opened` contains, at its path, with the component that places it.
pub(crate) fn placed(
    secrets: &[Secret],
    opened: &BTreeMap<SecretFile, Zeroizing<String>>,
) -> BTreeMap<Name, Placed> {
    let mut placed: BTreeMap<Name, Placed> = BTreeMap::new();
    for secret in secrets {
        let Some(value) = opened.get(&secret.file) else {
            continue;
        };
        let host = (placed.entry(secret.host.clone()))
            .or_insert_with(|| Placed::new(secret.component.clone()));
        let files = &mut host.secrets.files;
        files.insert(secret.path.clone(), value.as_bytes().to_vec());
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
    fn an_unowned_secret_is_held_by_a_part_of_the_host() {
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
            secrets.into_iter().find(token).map(|secret| secret.file)
        };
        fixture.files.sealed.insert(part.clone());
        assert_eq!(read(&fixture), Some(own.clone()));
        fixture.files.sealed.remove(&own);
        assert_eq!(read(&fixture), Some(part));
    }

    #[test]
    fn a_secret_held_by_two_parts_is_refused() {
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
    fn an_unread_or_unheld_secret_is_noted() {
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
            .filter(|secret| matches!(secret.file, SecretFile::Token { .. }));
        assert_eq!(tokens.count(), 0);
        let declaration = fixture.declaration();
        let mut components = declaration.components.values();
        assert!(components.all(|component| !component.instance.settings.contains_key("token")));
        let tokens = BTreeMap::from([
            (CLOUDFLARE, "cloudflare-token".to_owned()),
            (Name::from_static("github"), "github-token".to_owned()),
        ]);
        let locket = &fixture.files.lockets[&FIXTURE];
        let run = command(locket, &fixture.release, &tokens).expect("the command's");
        let tokened = run
            .iter()
            .filter(|(_, component)| component.instance.settings.contains_key("token"));
        assert_eq!(
            tokened.map(|(name, _)| name).collect::<Vec<_>>(),
            [&CLOUDFLARE]
        );
    }
}
