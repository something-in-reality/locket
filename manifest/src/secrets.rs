//! The sealed files each host reads, and where each is placed on it.
//!
//! A unit's file is a part's that the host is: `modules/<module>/<part>/secrets/<name>.secret`.
//! A user's is the user's own, `users/<user>/secrets/<name>.secret`, or else a part's of that
//! name. Each is a setting of the component on the host that places sealed files, the one whose
//! world exports `locket:secrets/opener`: a unit's by its name, a user's by `<user>/<name>`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schema::Name;
use schema::deploy::{Evaluated, Secrets};
use schema::interface::OPENER;

use crate::{Error, Files, Host, Locket, SecretFile, SecretName, Stated, UserName, declare};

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
    /// A user of a host reads a secret no file holds, and does not read it.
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
    /// A port of a name the edge does not yet forward: one of another host than the edge, or
    /// one that is not HTTPS's.
    Unforwarded {
        /// The name.
        name: String,
        /// The port.
        port: u16,
    },
}

impl fmt::Display for Note {
    /// Writes the note as a person reads it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Note::Unsealed { host, user, secret } => write!(
                f,
                "user `{user}` of `{host}` has no secret `{secret}`, which `locket.secrets` \
                 names: seal `users/{user}/secrets/{secret}.secret`"
            ),
            Note::Unread(file) => write!(f, "no host reads `{file}`"),
            Note::Unforwarded { name, port } => {
                write!(f, "port {port} of `{name}` is not forwarded")
            }
        }
    }
}

/// Returns each sealed file each host of `locket`, which `files` state, reads as `evaluated`
/// states, placed by the component of `release` on the host that exports
/// `locket:secrets/opener`; and the notes of each user's secret no file holds and each file no
/// host of any locket of `files` reads.
///
/// # Errors
///
/// Returns [`Error::Unsealed`] for a unit's secret no part of the host holds,
/// [`Error::SealedTwice`] for a secret several of the files it may be read from hold, and
/// [`Error::Unopened`] for a host that reads secrets and runs no one component that places them.
pub fn secrets(
    files: &Files,
    locket: &Locket,
    release: &BTreeMap<Name, Stated>,
    evaluated: &Evaluated,
) -> Result<(Vec<Secret>, Vec<Note>), Error> {
    let placed = declare::placements(locket, release);
    let mut secrets = Vec::new();
    let mut notes = Vec::new();
    for (name, host) in &locket.hosts {
        let configuration = files.configuration(&locket.name, name);
        let Some((_, evaluation)) = evaluated
            .hosts
            .iter()
            .find(|(evaluated, _)| *evaluated == configuration)
        else {
            continue;
        };
        let read = &evaluation.secrets;
        let mut held = Vec::new();
        for service in &read.services {
            let secret: SecretName = service.parse()?;
            let file =
                part(&files.sealed, name, host, &secret)?.ok_or_else(|| Error::Unsealed {
                    host: name.clone(),
                    secret: secret.clone(),
                })?;
            held.push((file, secret.to_string()));
        }
        for (user, names) in &read.users {
            let user: UserName = user.parse()?;
            for secret in names {
                let secret: SecretName = secret.parse()?;
                let own = SecretFile::User {
                    user: user.clone(),
                    name: secret.clone(),
                };
                let file = if files.sealed.contains(&own) {
                    Some(own)
                } else {
                    part(&files.sealed, name, host, &secret)?
                };
                match file {
                    Some(file) => held.push((file, format!("{user}/{secret}"))),
                    None => notes.push(Note::Unsealed {
                        host: name.clone(),
                        user: user.clone(),
                        secret,
                    }),
                }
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
            let configuration = files.configuration(&other.name, name);
            let evaluation = evaluated
                .hosts
                .iter()
                .find(|(evaluated, _)| *evaluated == configuration);
            if let Some((_, evaluation)) = evaluation {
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

/// Returns each file of `sealed` the host stated as `host`, which reads `read`, may read: a
/// user's own file of a secret, or else each part's of its name; and each part's of a unit's.
fn reads<'a>(
    sealed: &'a BTreeSet<SecretFile>,
    host: &'a Host,
    read: &'a Secrets,
) -> impl Iterator<Item = &'a SecretFile> {
    let parts = move |secret: &'a str| {
        sealed.iter().filter(move |file| match file {
            SecretFile::Module { module, part, name } => {
                name.as_str() == secret
                    && host.modules.iter().any(|entry| entry.takes(module, part))
            }
            SecretFile::User { .. } | SecretFile::Token { .. } => false,
        })
    };
    let services = read.services.iter().flat_map(move |secret| parts(secret));
    let users = read.users.iter().flat_map(move |(user, names)| {
        names.iter().flat_map(move |secret| {
            let own = sealed.iter().find(move |file| match file {
                SecretFile::User { user: owner, name } => {
                    owner.as_str() == user && name.as_str() == secret
                }
                SecretFile::Module { .. } | SecretFile::Token { .. } => false,
            });
            let parts: Box<dyn Iterator<Item = &'a SecretFile> + 'a> = match own {
                Some(own) => Box::new(std::iter::once(own)),
                None => Box::new(parts(secret)),
            };
            parts
        })
    });
    services.chain(users)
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
