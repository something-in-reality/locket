//! The secrets each host reads, and where each is placed on the host.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schema::Name;

use crate::{Class, Error, Host, Manifest, Sealed, SecretFile, SecretName, UserName, declare};

/// A secret that a host reads.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Secret {
    pub host: Name,
    pub source: Source,
    pub component: Name,
    /// The path below the host's secrets directory.
    pub path: String,
}

/// Where the value of a secret comes from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Sealed(SecretFile),
    Derived(SecretName),
}

/// A message about the files for a person to read.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Note {
    Unsealed {
        host: Name,
        user: UserName,
        secret: SecretName,
    },
    Unread(SecretFile),
}

impl fmt::Display for Note {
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
    /// Returns each secret that each host reads, and what is odd about the files.
    pub fn secrets(&self) -> Result<(Vec<Secret>, Vec<Note>), Error> {
        let Manifest { files, printed, .. } = *self;
        let locket = &files.locket;
        let evaluations = declare::evaluations(locket, printed);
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
            let switcher = Class::from(host.platform).switcher();
            secrets.extend(read.into_iter().map(|(source, path)| Secret {
                host: name.clone(),
                source,
                component: switcher.clone(),
                path,
            }));
        }
        let read: BTreeSet<&SecretFile> = (secrets.iter())
            .filter_map(|secret| match &secret.source {
                Source::Sealed(file) => Some(file),
                Source::Derived(_) => None,
            })
            .collect();
        notes.extend(
            files
                .sealed
                .keys()
                .filter(|file| !matches!(file, SecretFile::Token { .. }) && !read.contains(file))
                .map(|file| Note::Unread(file.clone())),
        );
        Ok((secrets, notes))
    }
}

/// Returns the owner's own file if there is one, and otherwise that of each part of `host` that has it.
fn sources<'a>(
    sealed: &'a BTreeMap<SecretFile, identity::Sealed>,
    host: &Host,
    secret: &SecretName,
    owner: Option<&UserName>,
) -> Vec<&'a SecretFile> {
    let own = |file: &&SecretFile| match file {
        SecretFile::User { user, name } => owner == Some(user) && name == secret,
        SecretFile::Module { .. } | SecretFile::Token { .. } => false,
    };
    if let Some(own) = sealed.keys().find(own) {
        return vec![own];
    }
    let part = |file: &&SecretFile| match file {
        SecretFile::Module { module, part, name } => {
            name == secret && host.modules.iter().any(|entry| entry.takes(module, part))
        }
        SecretFile::User { .. } | SecretFile::Token { .. } => false,
    };
    sealed.keys().filter(part).collect()
}
