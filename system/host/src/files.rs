//! The files of [`DIRECTORY`], each a resource `file <path>`: a sealed file, opened, and the
//! host's access to the locket's [`storage`]. What is published of one is whether it is
//! current, never its contents.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use controller::{Change, Resources};
use locket::filesystem::write;
use locket::key::derive::Kind;
use locket::schema::declaration::BACKUP;
use locket::schema::{Name, Report};
use locket::{Declared, key};
use serde::Serialize;
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, ErrorCode, OpenFlags, PathFlags,
};

use crate::error::failed;
use crate::resources::{State, Step};
use crate::{Error, Result, storage};

/// The directory of the host's secrets, as `nix/module.nix` has it.
pub const DIRECTORY: &str = "/run/secrets";

const FILE: &str = "file ";

const PASSWORD: &str = "storage/password";

/// Held by each write, as two of one file would share the partial file that a write goes through, and
/// while the files are listed, so that a partial one that is found is of a write that never ended.
static WRITING: futures::lock::Mutex<()> = futures::lock::Mutex::new(());

/// The files that a host is to have, by path, or why one cannot be placed.
pub type Files = BTreeMap<String, Result<Content, String>>;

/// What a file is to hold.
#[derive(Clone, PartialEq, Eq)]
pub enum Content {
    Bytes(Vec<u8>),
    Token(String),
    /// Not known yet, for this reason.
    Awaited(String),
}

impl fmt::Debug for Content {
    /// Leaves out the bytes, which may be a secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Content::Bytes(_) => f.write_str("Bytes(..)"),
            Content::Token(audience) => f.debug_tuple("Token").field(audience).finish(),
            Content::Awaited(why) => f.debug_tuple("Awaited").field(why).finish(),
        }
    }
}

/// What is found of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Placed {
    /// Whether it holds what is wanted. Any file does of a token, and of what is awaited.
    pub current: bool,
}

/// Returns the files that `declared` has for `host`: those of the storage, the password of the host's
/// backups, which `locket:key` derives for `controller`, the component that places them, and each secret,
/// which it opens.
pub(crate) async fn wanted(declared: &Declared, controller: &Name, host: &Name) -> Result<Files> {
    let declaration = &declared.declaration;
    let mut files = storage::wanted(declaration, host);
    let password = key::derive::derive(BACKUP.to_owned(), Kind::Password).await?;
    files.insert(PASSWORD.to_owned(), Ok(Content::Bytes(password)));
    let placer = declaration.components.get(controller);
    let sealed = placer.iter().flat_map(|placer| &placer.sealed);
    for (path, _) in sealed.filter(|(_, item)| item.0.contains_key(host)) {
        let opened = match key::open::secret(path.clone()).await {
            Ok(Some(opened)) => Ok(Content::Bytes(opened)),
            // The kernel opens the secrets of the declaration that it runs, which may be another
            // one.
            Ok(None) => Ok(Content::Awaited(
                "the declaration that the host runs has no such secret".to_owned(),
            )),
            Err(error) if error.is_transient() => return Err(error.into()),
            Err(error) => Err(error.to_string()),
        };
        files.insert(path.clone(), opened);
    }
    for (path, content) in &mut files {
        if !plain_names(path) {
            *content = Err(format!("`{path}` is not a path of plain names"));
        }
    }
    Ok(files)
}

fn plain_names(path: &str) -> bool {
    let plain = |part: &str| !["", ".", ".."].contains(&part) && !part.contains('\0');
    path.split('/').all(plain)
}

pub(crate) async fn find(wanted: &Files) -> Result<BTreeMap<String, Placed>> {
    let present = present().await?;
    let placed = present.into_iter().map(|(path, contents)| {
        let current = match wanted.get(&path) {
            Some(Ok(Content::Bytes(bytes))) => *bytes == contents,
            Some(Ok(Content::Token(_) | Content::Awaited(_))) => true,
            Some(Err(_)) | None => false,
        };
        (format!("{FILE}{path}"), Placed { current })
    });
    Ok(placed.collect())
}

pub(crate) fn plan<S, A>(
    wanted: &Files,
    found: &Resources<State<S>>,
) -> Vec<Change<State<S>, Step<A>>> {
    let current = |name: &str| {
        let state = found.get(name).map(|found| &found.state);
        matches!(state, Some(State::File(Placed { current: true })))
    };
    let written = wanted.iter().filter_map(|(path, content)| {
        let name = format!("{FILE}{path}");
        if current(&name) {
            return None;
        }
        let change = |steps| Change::to(name, State::File(Placed { current: true }), steps);
        Some(match content {
            Ok(content) => change(vec![Step::Write(path.clone(), content.clone())]),
            Err(why) => change(Vec::new()).refused(why),
        })
    });
    let paths = found.keys().filter_map(|name| name.strip_prefix(FILE));
    let stray = paths.filter(|path| !wanted.contains_key(*path));
    let removed = stray.map(|path| {
        let step = Step::Remove(path.to_owned());
        Change::delete(format!("{FILE}{path}"), vec![step])
    });
    written.chain(removed).collect()
}

pub(crate) async fn place(path: &str, content: &Content) -> Result<()> {
    let token;
    let bytes = match content {
        Content::Bytes(bytes) => bytes,
        Content::Token(audience) => {
            token = key::token::token(audience.clone()).await?;
            token.as_bytes()
        }
        Content::Awaited(why) => {
            return Err(Error::from(locket::schema::Error::Retry(why.clone())));
        }
    };
    let _writing = WRITING.lock().await;
    Ok(write(DIRECTORY, path, bytes).await?)
}

pub(crate) async fn remove(path: &str) -> Result<()> {
    let directory = locket::filesystem::directory(DIRECTORY).await?;
    match directory.unlink_file_at(path.to_owned()).await {
        Ok(()) | Err(ErrorCode::NoEntry) => Ok(()),
        Err(code) => Err(failed("remove", Path::new(DIRECTORY).join(path), code)),
    }
}

/// Returns `text`, which a program wrote, with `***` in place of the secrets of the host's files, or
/// nothing where the files cannot be read.
pub async fn masked(text: &str) -> String {
    match present().await {
        Ok(files) => mask(text, files.values()),
        Err(error) => {
            eprintln!(
                "failed to mask what a program wrote, so it is left out: {}",
                Report::new(&error)
            );
            String::new()
        }
    }
}

/// The characters from which a text of a secret is masked. A shorter one is part of other words.
const LEAST: usize = 8;

/// Returns `text` with `***` in place of each line of `secrets`, and of each value of one that is
/// `<name>=<value>`, of [`LEAST`] characters or more.
fn mask<'a>(text: &str, secrets: impl IntoIterator<Item = &'a Vec<u8>>) -> String {
    let secrets = secrets
        .into_iter()
        .map(|secret| String::from_utf8_lossy(secret));
    let secrets: Vec<_> = secrets.collect();
    let lines = secrets.iter().flat_map(|secret| secret.lines());
    let texts = lines.flat_map(|line| {
        let value = line.split_once('=').map(|(_, value)| value);
        [
            Some(line),
            value.map(|value| value.trim_matches(['"', '\'', ' '])),
        ]
    });
    let texts = texts.flatten().map(str::trim);
    let mut texts: Vec<&str> = texts.filter(|text| text.chars().count() >= LEAST).collect();
    // One may be a part of another.
    texts.sort_unstable_by_key(|text| Reverse(text.len()));
    let masked = |text: String, secret: &str| text.replace(secret, "***");
    texts.into_iter().fold(text.to_owned(), masked)
}

/// Returns each file below [`DIRECTORY`], by path, with its contents.
async fn present() -> Result<BTreeMap<String, Vec<u8>>> {
    let _writing = WRITING.lock().await;
    let directory = locket::filesystem::directory(DIRECTORY).await?;
    let mut files = BTreeMap::new();
    let mut pending: Vec<(String, Option<Descriptor>)> = vec![(String::new(), None)];
    while let Some((prefix, opened)) = pending.pop() {
        let listed = opened.as_ref().unwrap_or(&directory);
        let (entries, end) = listed.read_directory();
        let entries = entries.collect().await;
        end.await
            .map_err(|code| failed("list", Path::new(DIRECTORY).join(&prefix), code))?;
        for entry in entries {
            let path = format!("{prefix}{}", entry.name);
            match entry.type_ {
                DescriptorType::RegularFile => {
                    if let Some(content) = locket::filesystem::read(DIRECTORY, &path).await? {
                        files.insert(path, content);
                    }
                }
                DescriptorType::Directory => {
                    let below = directory
                        .open_at(
                            PathFlags::empty(),
                            path.clone(),
                            OpenFlags::DIRECTORY,
                            DescriptorFlags::READ,
                        )
                        .await
                        .map_err(|code| failed("open", Path::new(DIRECTORY).join(&path), code))?;
                    pending.push((format!("{path}/"), Some(below)));
                }
                _ => {}
            }
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::{mask, plain_names};

    #[test]
    fn a_path_that_leaves_the_directory_is_not_plain() {
        for path in ["../etc/passwd", "a//b", "a/.", ""] {
            assert!(!plain_names(path), "{path}");
        }
        assert!(plain_names("users/user/.config/token"));
    }

    #[test]
    fn each_long_line_of_a_secret_is_masked_and_a_short_one_stays() {
        let secrets = [
            "-----BEGIN PRIVATE KEY-----\nMIGHAgEAMBMGByqG\nSM49AgEG\nYQ==\n-----END PRIVATE KEY-----\n",
            "MIGHAgEAMBMGByqGSM49\n",
            "PASSWORD=\"correct horse\"\nPORT=5432\n",
            "secret7\n",
        ];
        let secrets = secrets.map(|secret| secret.as_bytes().to_vec());
        for (written, expected) in [
            ("bad key MIGHAgEAMBMGByqG", "bad key ***"),
            ("SM49AgEG\nYQ==", "***\nYQ=="),
            ("bad key MIGHAgEAMBMGByqGSM49.", "bad key ***."),
            ("no login with `correct horse`", "no login with `***`"),
            ("line 1: PASSWORD=\"correct horse\"", "line 1: ***"),
            ("no answer on port 5432", "no answer on port 5432"),
            ("secret7 is unknown", "secret7 is unknown"),
        ] {
            assert_eq!(mask(written, &secrets), expected);
        }
    }
}
