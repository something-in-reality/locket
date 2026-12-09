//! The secrets a host reads: what its configuration states of them (`locket.opened`), each with
//! the file of the locket's directory that holds it; and the notes of the secrets no file holds
//! and the files no host reads.
//!
//! A service's secret is held by a file of a part of a module the host takes. A user's is held by
//! the user's own file, or else by a module's of its name.

use std::collections::{BTreeMap, BTreeSet};

use locket::schema::Name;
use locket::schema::deploy::{Note, Secret, SecretFile, SecretName, UserName};
use manifest::Manifest;
use serde::Deserialize;

use crate::Error;

/// What a host's configuration states it reads: `locket.opened` (`nix/modules/secrets.nix`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opened {
    /// The names of the secrets its services read.
    pub services: BTreeSet<SecretName>,
    /// The names of the secrets each user reads, by user.
    pub users: BTreeMap<UserName, BTreeSet<SecretName>>,
}

/// Returns the secrets the host `host`, which takes the modules `modules`, reads, as `opened`
/// states them, each with the file of `files` that holds it; and a note of each user's secret no
/// file holds, which the user does not read.
///
/// # Errors
///
/// Returns [`Error::Unsealed`] for a service's secret no module of the host holds, and
/// [`Error::SealedTwice`] for a secret several of the files it may be read from hold.
pub fn read(
    host: &Name,
    modules: &[String],
    opened: &Opened,
    files: &BTreeSet<SecretFile>,
) -> Result<(Vec<Secret>, Vec<Note>), Error> {
    let module = |name: &SecretName| -> Result<Option<SecretFile>, Error> {
        let held: Vec<&SecretFile> = files
            .iter()
            .filter(|file| match file {
                SecretFile::Module {
                    module, name: held, ..
                } => held == name && modules.iter().any(|taken| taken == module.as_str()),
                SecretFile::User { .. } | SecretFile::Component { .. } => false,
            })
            .collect();
        match held[..] {
            [] => Ok(None),
            [file] => Ok(Some(file.clone())),
            _ => Err(Error::SealedTwice {
                host: host.clone(),
                secret: name.clone(),
                files: held.into_iter().cloned().collect(),
            }),
        }
    };
    let mut secrets = Vec::new();
    for name in &opened.services {
        let file = module(name)?.ok_or_else(|| Error::Unsealed {
            host: host.clone(),
            secret: name.clone(),
        })?;
        secrets.push(Secret {
            name: name.clone(),
            user: None,
            file,
        });
    }
    let mut notes = Vec::new();
    for (user, names) in &opened.users {
        for name in names {
            let own = SecretFile::User {
                user: user.clone(),
                name: name.clone(),
            };
            let file = if files.contains(&own) {
                Some(own)
            } else {
                module(name)?
            };
            match file {
                Some(file) => secrets.push(Secret {
                    name: name.clone(),
                    user: Some(user.clone()),
                    file,
                }),
                None => notes.push(Note::Unsealed {
                    host: host.clone(),
                    user: user.clone(),
                    secret: name.clone(),
                }),
            }
        }
    }
    Ok((secrets, notes))
}

/// Returns a note of each of `files`, the locket's sealed files, that no host reads, as `read`
/// holds what each reads, and that is the secret of no component of `manifest`.
pub fn unread<'a>(
    manifest: &Manifest,
    files: &BTreeSet<SecretFile>,
    read: impl IntoIterator<Item = &'a Secret>,
) -> Vec<Note> {
    let read: BTreeSet<&SecretFile> = read.into_iter().map(|secret| &secret.file).collect();
    let stated = |file: &SecretFile| match file {
        SecretFile::Component { component, name } => manifest
            .components
            .get(component)
            .is_some_and(|stated| stated.secrets.contains(name)),
        SecretFile::Module { .. } | SecretFile::User { .. } => false,
    };
    files
        .iter()
        .filter(|file| !read.contains(file) && !stated(file))
        .map(|file| Note::Unread(file.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> SecretName {
        text.parse().expect("a secret's name")
    }

    fn file(text: &str) -> SecretFile {
        text.parse().expect("a secret's file")
    }

    fn files(paths: &[&str]) -> BTreeSet<SecretFile> {
        paths.iter().map(|path| file(path)).collect()
    }

    fn host() -> Name {
        Name::from_static("mail")
    }

    fn modules() -> Vec<String> {
        vec!["mail-server".into(), "dev".into()]
    }

    fn opened(services: &[&str], users: &[(&str, &[&str])]) -> Opened {
        Opened {
            services: services.iter().map(|secret| name(secret)).collect(),
            users: users
                .iter()
                .map(|&(user, names)| {
                    let user = user.parse().expect("a user");
                    (user, names.iter().map(|secret| name(secret)).collect())
                })
                .collect(),
        }
    }

    // A service's secret is the file of a module the host takes. A user's is the user's own file,
    // else a module's; one no file holds is noted and not read.
    #[test]
    fn a_host_reads_its_modules_and_its_users_own_secrets() {
        let files = files(&[
            "modules/mail-server/stalwart/secrets/resend-key.secret",
            "modules/dev/git/secrets/api-token.secret",
            "modules/other/relay/secrets/password.secret",
            "users/dyl/secrets/mail-password.secret",
        ]);
        let opened = opened(
            &["resend-key"],
            &[("dyl", &["mail-password", "api-token", "netrc"])],
        );
        let (secrets, notes) = read(&host(), &modules(), &opened, &files).expect("the secrets");
        let placed: Vec<(String, String)> = secrets
            .iter()
            .map(|secret| (secret.place(), secret.file.to_string()))
            .collect();
        let at = |place: &str, file: &str| (place.to_owned(), file.to_owned());
        assert_eq!(
            placed,
            [
                at(
                    "resend-key",
                    "modules/mail-server/stalwart/secrets/resend-key.secret"
                ),
                at("dyl/api-token", "modules/dev/git/secrets/api-token.secret"),
                at(
                    "dyl/mail-password",
                    "users/dyl/secrets/mail-password.secret"
                ),
            ]
        );
        let unsealed = Note::Unsealed {
            host: host(),
            user: "dyl".parse().expect("a user"),
            secret: name("netrc"),
        };
        assert_eq!(notes, [unsealed]);
    }

    // A service's secret no module of the host holds is refused, as is one two of its modules
    // hold; a module the host does not take holds none of its secrets.
    #[test]
    fn a_secret_no_module_or_two_modules_of_the_host_hold_is_refused() {
        let opened = opened(&["password"], &[]);
        let other = files(&["modules/other/relay/secrets/password.secret"]);
        let refused = read(&host(), &modules(), &opened, &other);
        assert!(
            matches!(&refused, Err(Error::Unsealed { secret, .. }) if *secret == name("password")),
            "{refused:?}"
        );
        let twice = files(&[
            "modules/mail-server/stalwart/secrets/password.secret",
            "modules/dev/git/secrets/password.secret",
        ]);
        let refused = read(&host(), &modules(), &opened, &twice);
        assert!(
            matches!(&refused, Err(Error::SealedTwice { files, .. }) if files.len() == 2),
            "{refused:?}"
        );
    }

    // A file no host reads and no component states is noted.
    #[test]
    fn a_file_no_host_reads_and_no_component_states_is_noted() {
        let manifest: Manifest = "name = \"home\"\nstores = []\n[components.cloudflare]\n\
                                  hosts = []\nsecrets = [\"token\"]"
            .parse()
            .expect("the locket's file");
        let files = files(&[
            "modules/mail-server/stalwart/secrets/resend-key.secret",
            "modules/mail-server/stalwart/secrets/old.secret",
            "secrets/cloudflare/token.secret",
            "secrets/cloudflare/old.secret",
        ]);
        let resend = Secret {
            name: name("resend-key"),
            user: None,
            file: file("modules/mail-server/stalwart/secrets/resend-key.secret"),
        };
        assert_eq!(
            unread(&manifest, &files, [&resend]),
            [
                Note::Unread(file("modules/mail-server/stalwart/secrets/old.secret")),
                Note::Unread(file("secrets/cloudflare/old.secret")),
            ]
        );
    }

    #[test]
    fn what_a_person_reads_of_a_note() {
        let notes = [
            Note::Unsealed {
                host: host(),
                user: "dyl".parse().expect("a user"),
                secret: name("netrc"),
            },
            Note::Unread(file("modules/mail-server/stalwart/secrets/old.secret")),
        ];
        let read: String = notes.iter().map(|note| format!("{note}\n")).collect();
        expect_test::expect![[r#"
            user `dyl` of `mail` has no secret `netrc`, which `locket.secrets` names: seal `users/dyl/secrets/netrc.secret`
            no host reads the secret `modules/mail-server/stalwart/secrets/old.secret`
        "#]]
        .assert_eq(&read);
    }
}
