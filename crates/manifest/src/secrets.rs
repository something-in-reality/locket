//! The sealed files each host reads, and where each is placed on it.
//!
//! A host reads each of its `locket.secrets`. One with no owner is a part's that the host is:
//! `modules/<module>/<part>/secrets/<name>.secret`. One with an owner is the owner's own,
//! `users/<owner>/secrets/<name>.secret`, or else a part's of that name. Each is a setting of the
//! component on the host that places sealed files, the one whose world exports
//! `locket:secrets/opener`: by its name, or an owner's by `<owner>/<name>`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schema::Name;
use schema::interface::OPENER;

use crate::{
    Error, Evaluated, Files, Host, Locket, SecretFile, SecretName, Stated, UserName, declare,
};

/// A sealed file a host reads, as the setting of the component that places it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Secret {
    /// The host.
    pub host: Name,
    /// The file that holds it.
    pub file: SecretFile,
    /// The component on the host that places it.
    pub component: Name,
    /// The setting it is: its name, or a user's `<user>/<name>`.
    pub setting: String,
}

/// What a person reads of the files, which changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Note {
    /// The owner of a secret a host reads holds no file of it, and no part does.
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
    /// Writes the note as a person reads it.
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

/// Returns each sealed file each host of `locket`, of `files`, reads as `evaluated` states,
/// placed by the component of `release` on the host that exports
/// `locket:secrets/opener`; and the notes of each owned secret no file holds and each file no
/// host of any locket of `files` reads.
///
/// # Errors
///
/// Returns [`Error::Unsealed`] for a secret with no owner that no part of the host holds,
/// [`Error::SealedTwice`] for a secret several of the files it may be read from hold, and
/// [`Error::Unopened`] for a host that reads secrets and runs no one component that places them.
pub(crate) fn secrets(
    files: &Files,
    locket: &Locket,
    release: &BTreeMap<Name, Stated>,
    evaluated: &Evaluated,
) -> Result<(Vec<Secret>, Vec<Note>), Error> {
    let evaluations = declare::evaluations(locket, evaluated);
    let placed = declare::placements(locket, release, &evaluations);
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
        let openers: Vec<&Name> = placed
            .iter()
            .filter(|(component, hosts)| {
                let world = &release[*component].world;
                hosts.contains(name) && world.exports.iter().any(|export| export == OPENER)
            })
            .map(|(component, _)| component)
            .collect();
        let [opener] = openers[..] else {
            return Err(Error::Unopened(name.clone()));
        };
        secrets.extend(held.into_iter().map(|(file, setting)| Secret {
            host: name.clone(),
            file,
            component: opener.clone(),
            setting,
        }));
    }
    let mut read: BTreeSet<&SecretFile> = secrets.iter().map(|secret| &secret.file).collect();
    for other in files
        .lockets
        .values()
        .filter(|other| other.name != locket.name)
    {
        for (name, host) in &other.hosts {
            if let Some(evaluation) = evaluated.host(&other.name, name) {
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

/// Returns each file of `sealed` the host stated as `host`, which reads `read`, may read: an
/// owner's own file of a secret, or else each part's of its name.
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

/// Returns the file of a part the host `name`, stated as `host`, is that holds `secret`, of
/// `sealed`; `None` where none does.
///
/// # Errors
///
/// Returns [`Error::SealedTwice`] where several do.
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

/// Returns the settings `secrets` are, sealed as `sealed` holds them: by component and setting,
/// the bytes sealed to each host.
pub(crate) fn settings(
    secrets: &[Secret],
    sealed: &BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>>,
) -> BTreeMap<Name, BTreeMap<String, BTreeMap<Name, Vec<u8>>>> {
    let mut settings: BTreeMap<Name, BTreeMap<String, BTreeMap<Name, Vec<u8>>>> = BTreeMap::new();
    for secret in secrets {
        let key = (secret.component.clone(), secret.setting.clone());
        let Some(bytes) = sealed.get(&key).and_then(|to| to.get(&secret.host)) else {
            continue;
        };
        let setting = settings.entry(secret.component.clone()).or_default();
        let to = setting.entry(secret.setting.clone()).or_default();
        to.insert(secret.host.clone(), bytes.clone());
    }
    settings
}

#[cfg(test)]
mod tests {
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
        let unsealed = Error::Unsealed {
            host: MAC,
            secret: "sync-key".parse().expect("a secret's name"),
        };
        assert_eq!(fixture.declare(), Err(unsealed));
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
            let token = |secret: &Secret| secret.host == EXETER && secret.setting == "alice/token";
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
        let twice = Error::SealedTwice {
            host: EXETER,
            secret: "resend-key".parse().expect("a secret's name"),
            files: vec![base, file("modules/mail/server/secrets/resend-key.secret")],
        };
        assert_eq!(fixture.declare(), Err(twice));
    }

    #[test]
    fn a_host_with_secrets_needs_one_opener() {
        let mut fixture = Fixture::new();
        fixture.release.remove(&SECRETS);
        assert_eq!(fixture.declare(), Err(Error::Unopened(EXETER)));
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
        let declared = fixture.declare().expect("the fixture's declaration");
        let mut components = declared.declaration.components.values();
        assert!(components.all(|component| !component.settings.contains_key("token")));
        let tokens = BTreeMap::from([
            (CLOUDFLARE, "cloudflare-token".to_owned()),
            (Name::from_static("github"), "github-token".to_owned()),
        ]);
        let run = command(&fixture.files, &fixture.release, &tokens).expect("the command's");
        let tokened = run
            .iter()
            .filter(|(_, component)| component.settings.contains_key("token"));
        assert_eq!(
            tokened.map(|(name, _)| name).collect::<Vec<_>>(),
            [&CLOUDFLARE]
        );
    }
}
