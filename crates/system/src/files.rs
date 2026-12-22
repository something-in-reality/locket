//! The files of the host's secrets directory, [`DIRECTORY`], each a thing `file <path>`: a module's
//! secret at `<name>`, a user's at `<user>/<name>`, a guest's credential at `<guest>.cred`, and a
//! bucket's access at `buckets/<bucket>/<file>`.
//!
//! The declaration has each secret as an item of its own, sealed to the component that places the
//! host's files and named by the file's path, which `locket:key` opens on that host. What is no
//! secret it has as it is ([`Host::files`]): a text, or the audience of a token, which a bucket's
//! services exchange with the bucket's vendor (workload identity federation).
//!
//! What is published of a file is whether its contents are the ones declared, and never the
//! contents. A token is written once as its thing is made, and [`refreshing`] writes each again
//! every [`REFRESH`], whether or not the database answers.
//!
//! [`Host::files`]: locket::schema::declaration::Host::files

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use futures::StreamExt as _;
use locket::filesystem::write;
use locket::schema::declaration::{Declaration, File};
use locket::schema::{Name, Report};
use locket::{Declared, declarations, key, retry};
use maker::{Change, Things};
use serde::{Deserialize, Serialize};
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, ErrorCode, OpenFlags, PathFlags,
};

use crate::error::failed;
use crate::host::{State, Step};
use crate::{Error, Result};

/// The directory of the host's secrets: nix's `locket.secretsDirectory`.
pub const DIRECTORY: &str = "/run/secrets";

/// How often each token is written again: twice during a token's one-hour lifetime.
pub const REFRESH: Duration = Duration::from_secs(30 * 60);

/// What the name of each file's thing begins with. The rest is its path.
const FILE: &str = "file ";

/// Locked while a file is written: each write goes through a hidden file beside it, which two writes
/// of one file would share.
static WRITING: futures::lock::Mutex<()> = futures::lock::Mutex::new(());

/// The files that a host is to have, by path, or why one cannot be placed.
pub type Files = BTreeMap<String, Result<Content, String>>;

/// What a file is to hold.
#[derive(Clone, PartialEq, Eq)]
pub enum Content {
    /// These bytes.
    Bytes(Vec<u8>),
    /// A token for this audience.
    Token(String),
}

impl fmt::Debug for Content {
    /// Writes what the file is to hold, without the bytes, which may be a secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Content::Bytes(_) => f.write_str("Bytes(..)"),
            Content::Token(audience) => f.debug_tuple("Token").field(audience).finish(),
        }
    }
}

/// What is found of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placed {
    /// Whether it holds what the declaration says, or for a token, whether there is one.
    pub current: bool,
}

/// Returns the files that `declared` has for `host`, whose component `maker` places them, with each
/// secret opened.
///
/// # Errors
///
/// Returns the kernel's error where it cannot answer now.
pub(crate) async fn wanted(declared: &Declared, maker: &Name, host: &Name) -> Result<Files> {
    let declaration = &declared.declaration;
    let plain = declaration.hosts.get(host).map(|host| host.files.clone());
    let plain = plain.unwrap_or_default().into_iter().map(|(path, file)| {
        let content = match file {
            File::Text(text) => Content::Bytes(text.into_bytes()),
            File::Token(audience) => Content::Token(audience),
        };
        (path, Ok(content))
    });
    let mut files: Files = plain.collect();
    let placer = declaration.components.get(maker);
    let sealed = placer.iter().flat_map(|placer| &placer.sealed);
    for (path, _) in sealed.filter(|(_, item)| item.0.contains_key(host)) {
        let opened = match key::open::open(path.clone()).await {
            Ok(Some(opened)) => Ok(Content::Bytes(opened)),
            // The kernel stores a newer declaration, which has no such item.
            Ok(None) => continue,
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

/// Returns whether `path` is a relative path of plain names, so that a write to it stays in the
/// directory.
fn plain_names(path: &str) -> bool {
    let plain = |part: &str| !part.is_empty() && !part.starts_with('.') && !part.contains('\0');
    path.split('/').all(plain)
}

/// Returns each file of [`DIRECTORY`], by the name of its thing.
///
/// # Errors
///
/// Returns [`Error::Locket`] if the directory or a file cannot be read.
pub(crate) async fn find(wanted: &Files) -> Result<BTreeMap<String, Placed>> {
    let present = present().await?;
    let placed = present.into_iter().map(|(path, contents)| {
        let current = match wanted.get(&path) {
            Some(Ok(Content::Bytes(bytes))) => *bytes == contents,
            Some(Ok(Content::Token(_))) => true,
            Some(Err(_)) | None => false,
        };
        (format!("{FILE}{path}"), Placed { current })
    });
    Ok(placed.collect())
}

/// Returns the changes that write each file of `wanted` that is not current, and remove every file
/// that is not wanted.
pub(crate) fn plan<S, A>(wanted: &Files, found: &Things<State<S>>) -> Vec<Change<Step<A>>> {
    let current = |name: &str| {
        let state = found.get(name).map(|found| &found.state);
        matches!(state, Some(State::File(Placed { current: true })))
    };
    let written = wanted.iter().filter_map(|(path, content)| {
        let name = format!("{FILE}{path}");
        if current(&name) {
            return None;
        }
        let change = Change::to(name, &Placed { current: true }, Vec::new());
        Some(match content {
            Ok(content) => Change {
                steps: Ok(vec![Step::Write(path.clone(), content.clone())]),
                ..change
            },
            Err(why) => change.refused(why),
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

/// Writes `content` as the file `path` of [`DIRECTORY`].
///
/// # Errors
///
/// Returns [`Error::Locket`] if the file is not written, or the kernel issues no token.
pub(crate) async fn place(path: &str, content: &Content) -> Result<()> {
    let token;
    let bytes = match content {
        Content::Bytes(bytes) => bytes,
        Content::Token(audience) => {
            token = key::token::token(audience.clone()).await?;
            token.as_bytes()
        }
    };
    let _writing = WRITING.lock().await;
    Ok(write(DIRECTORY, path, bytes).await?)
}

/// Removes the file `path` of [`DIRECTORY`], if there is one.
///
/// # Errors
///
/// Returns [`Error::Locket`] if the file is not removed.
pub(crate) async fn remove(path: &str) -> Result<()> {
    let directory = locket::filesystem::directory(DIRECTORY).await?;
    match directory.unlink_file_at(path.to_owned()).await {
        Ok(()) | Err(ErrorCode::NoEntry) => Ok(()),
        Err(code) => Err(failed("remove", Path::new(DIRECTORY).join(path), code)),
    }
}

/// Writes each token that the newest declaration has for `host` again every [`REFRESH`], for as long
/// as the component runs. A write that fails transiently is retried with backoff.
pub async fn refreshing(host: &Name) -> Infallible {
    loop {
        locket::sleep(REFRESH).await;
        let written = retry("writing the tokens", || async {
            let Some(newest) = declarations().next().await else {
                return Ok::<_, Error>(());
            };
            for (path, audience) in tokens(&newest?.declaration, host) {
                place(path, &Content::Token(audience.clone())).await?;
            }
            Ok(())
        });
        if let Err(error) = written.await {
            eprintln!("failed to write the tokens: {}", Report::new(&error));
        }
    }
}

/// Returns the path and the audience of each token that `declaration` has for `host`.
fn tokens<'a>(
    declaration: &'a Declaration,
    host: &Name,
) -> impl Iterator<Item = (&'a String, &'a String)> {
    let files = declaration.hosts.get(host).map(|host| &host.files);
    let files = files.into_iter().flatten();
    files.filter_map(|(path, file)| match file {
        File::Token(audience) => Some((path, audience)),
        File::Text(_) => None,
    })
}

/// Returns every file of [`DIRECTORY`] and its directories, by path, with its contents. One whose
/// name begins with a period is a write that has not ended.
async fn present() -> Result<BTreeMap<String, Vec<u8>>> {
    let directory = locket::filesystem::directory(DIRECTORY).await?;
    let mut files = BTreeMap::new();
    let mut pending: Vec<(String, Option<Descriptor>)> = vec![(String::new(), None)];
    while let Some((prefix, opened)) = pending.pop() {
        let listed = opened.as_ref().unwrap_or(&directory);
        let (entries, end) = listed.read_directory();
        let entries = entries.collect().await;
        end.await
            .map_err(|code| failed("list", Path::new(DIRECTORY).join(&prefix), code))?;
        let entries = entries.into_iter();
        for entry in entries.filter(|entry| !entry.name.starts_with('.')) {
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
    use maker::Found;

    use super::*;

    /// Returns what is planned, each change as its thing, whether it writes, and why it is refused.
    fn planned(wanted: &Files, found: &[(&str, bool)]) -> Vec<(String, bool, Option<String>)> {
        let found = found.iter().map(|&(path, current)| {
            let state = State::<()>::File(Placed { current });
            (format!("{FILE}{path}"), Found::ours(state))
        });
        let changes = plan::<(), ()>(wanted, &found.collect());
        let shown = changes.into_iter().map(|change| {
            let writes = change.to.is_some();
            (change.thing, writes, change.steps.err())
        });
        shown.collect()
    }

    #[test]
    fn a_file_is_written_unless_it_is_current_and_one_not_declared_is_removed() {
        let content = Ok(Content::Bytes(b"re_1".to_vec()));
        let token = Ok(Content::Token("audience".to_owned()));
        let wanted = Files::from([
            ("resend-key".to_owned(), content),
            ("buckets/backup/token".to_owned(), token),
            ("broken".to_owned(), Err("it does not open".to_owned())),
        ]);
        let current = [("resend-key", true), ("buckets/backup/token", true)];
        let broken = (
            "file broken".to_owned(),
            true,
            Some("it does not open".to_owned()),
        );
        assert_eq!(planned(&wanted, &current), std::slice::from_ref(&broken));
        let changed = [("resend-key", false), ("stray", false)];
        let written = |path: &str| (format!("file {path}"), true, None);
        let expected = [
            broken,
            written("buckets/backup/token"),
            written("resend-key"),
            ("file stray".to_owned(), false, None),
        ];
        assert_eq!(planned(&wanted, &changed), expected);
    }

    #[test]
    fn a_path_that_leaves_the_directory_is_not_plain() {
        for path in ["../etc/passwd", "a//b", ".hidden", ""] {
            assert!(!plain_names(path), "{path}");
        }
        assert!(plain_names("buckets/backup/token"));
    }
}
