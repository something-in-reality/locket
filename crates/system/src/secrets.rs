//! The host's sealed files, which the component that activates the host places: `nixos` on a
//! NixOS host, `nix-darwin` on a Mac.
//!
//! The command seals to that component, as the item [`ITEM`], the host's sealed files
//! ([`Secrets`]). The component places them again for each declaration it follows, before it
//! switches the host to that declaration's system; a change of items replaces no instance.
//! [`place`] opens the item through `locket:kernel/identity`, which reads it from the kernel's
//! newest declaration, and writes each file below [`DIRECTORY`], which the grant `unsafe` reaches
//! below `/`, at its path: a module's secret at `<name>`, a user's at `<user>/<name>`, a bucket's
//! access at `buckets/<bucket>/<file>`, and a guest's credential at `<guest>.cred`. It writes a
//! file only if its content differs, and removes every other file there but the token files
//! ([`plan`]), so a declaration that changes no file changes nothing. Each file is written whole
//! ([`locket::filesystem::write`]).
//!
//! Each token file holds a token that `locket:kernel/identity` issues for the file's audience,
//! which a bucket's services exchange with the bucket's vendor (workload identity federation).
//! [`place`] writes each token file, and [`refresh`] writes them again every [`REFRESH`], opening
//! the item again each time; a write that fails transiently is retried with backoff ([`retry`]).
//! [`refreshing`] runs a component's work beside [`refresh`]. The two write one at a time: each
//! write goes through a hidden file beside its path, which a placement would otherwise remove,
//! and which two writes of one token file would share.
use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::future::Future;
use std::pin::pin;
use std::time::Duration;

use futures::future::{Either, select};
use locket::filesystem::{failed, write};
use locket::schema::secrets::{ITEM, Secrets};
use locket::schema::{Report, Transient as _};
use locket::{identity, retry};
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, OpenFlags, PathFlags,
};

use crate::{Error, Result};

/// The directory of the host's sealed files: nix's `locket.secretsDirectory`.
pub const DIRECTORY: &str = "/run/secrets";

/// How often each token file is written again: twice during a token's one-hour lifetime.
pub const REFRESH: Duration = Duration::from_secs(30 * 60);

/// Locked while [`place`] or [`refresh`] writes to [`DIRECTORY`], so that they write one at a time.
static WRITING: futures::lock::Mutex<()> = futures::lock::Mutex::new(());

/// The changes that [`place`] applies to the directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// The files to write, by path, with their contents.
    pub writes: BTreeMap<String, Vec<u8>>,
    /// The paths of the files to remove.
    pub removals: BTreeSet<String>,
}

/// Returns the plan that writes the files of `secrets` into a directory holding the files
/// `present`, by their path below the directory, with their contents. Afterwards the directory
/// holds each file of `secrets`, its token files, and no other file. A file that already has its
/// contents is not written.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for the path of a file or a token file that is not a relative path
/// of plain names: one of whose parts is empty, starts with `.`, or contains NUL.
pub fn plan(secrets: &Secrets, present: &BTreeMap<String, Vec<u8>>) -> Result<Plan> {
    let mut paths = secrets.files.keys().chain(secrets.tokens.keys());
    paths.try_for_each(|path| file(path))?;
    let kept =
        |path: &String| secrets.files.contains_key(path) || secrets.tokens.contains_key(path);
    let removals = present.keys().filter(|path| !kept(path)).cloned().collect();
    let writes = (secrets.files.iter())
        .filter(|(path, contents)| present.get(*path) != Some(*contents))
        .map(|(path, contents)| (path.clone(), contents.clone()))
        .collect();
    Ok(Plan { writes, removals })
}

/// Checks that `path` is a relative path of plain names, so that a write to it stays in the
/// directory.
fn file(path: &str) -> Result<()> {
    let plain = |part: &str| !part.is_empty() && !part.starts_with('.') && !part.contains('\0');
    if path.split('/').all(plain) {
        Ok(())
    } else {
        Err(Error::Invalid {
            what: "path of a sealed file",
            value: path.to_owned(),
        })
    }
}

/// Returns the output of `work`, which runs beside [`refresh`].
pub async fn refreshing<T>(work: impl Future<Output = T>) -> T {
    match select(pin!(work), pin!(refresh())).await {
        Either::Left((done, _)) => done,
        Either::Right((never, _)) => match never {},
    }
}

/// Places the host's sealed files ([`place`]), retrying a transient failure with backoff. A
/// permanent failure is written to standard error, and the caller goes on, so that a version
/// that cannot place the files still switches to a system that can.
pub async fn placed() {
    let placing = retry(
        "placing the host's sealed files",
        Error::is_transient,
        place,
    );
    if let Err(error) = placing.await {
        eprintln!(
            "failed to place the host's sealed files: {}",
            Report::new(&error)
        );
    }
}

/// Opens the host's sealed files, the item [`ITEM`], writes them to [`DIRECTORY`] as [`plan`]
/// plans, and writes a token to each of their token files. A host with no such item has no sealed
/// files.
///
/// # Errors
///
/// Returns the kernel's error, [`Error::Locket`] for an item that is not [`Secrets`] or a file
/// that is not written or removed, and the errors of [`plan`].
pub async fn place() -> Result<()> {
    let secrets = opened().await?;
    let _writing = WRITING.lock().await;
    let directory = locket::filesystem::directory(DIRECTORY).await?;
    let plan = plan(&secrets, &files(&directory).await?)?;
    for (path, contents) in &plan.writes {
        write(DIRECTORY, path, contents).await?;
    }
    for path in plan.removals {
        let removed = directory.unlink_file_at(path.clone()).await;
        removed.map_err(|code| failed(&format!("remove `{path}`"), code))?;
    }
    tokened(&secrets.tokens).await
}

/// Writes a fresh token to each token file of the host's sealed files every [`REFRESH`], opening
/// the item again each time, while [`place`] does not write. A write that fails transiently is
/// retried with backoff.
pub async fn refresh() -> Infallible {
    loop {
        locket::sleep(REFRESH).await;
        let written = retry("writing the tokens", Error::is_transient, || async {
            let tokens = opened().await?.tokens;
            let _writing = WRITING.lock().await;
            tokened(&tokens).await
        });
        if let Err(error) = written.await {
            eprintln!("failed to write the tokens: {}", Report::new(&error));
        }
    }
}

/// Returns the host's sealed files, opened from the item [`ITEM`]: none if the host has no such
/// item.
async fn opened() -> Result<Secrets> {
    match identity::open(ITEM.to_owned()).await? {
        Some(opened) => Ok(locket::schema::decode(&opened)?),
        None => Ok(Secrets::default()),
    }
}

/// Writes a token for its audience to each file of `tokens` in [`DIRECTORY`], by its path.
async fn tokened(tokens: &BTreeMap<String, String>) -> Result<()> {
    for (path, audience) in tokens {
        let token = identity::token(audience.clone()).await?;
        write(DIRECTORY, path, token.as_bytes()).await?;
    }
    Ok(())
}

/// Returns every file in `directory` or its subdirectories, keyed by path, with its content.
async fn files(directory: &Descriptor) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut pending: Vec<(String, Option<Descriptor>)> = vec![(String::new(), None)];
    while let Some((prefix, opened)) = pending.pop() {
        let listed = opened.as_ref().unwrap_or(directory);
        let (entries, end) = listed.read_directory();
        let entries = entries.collect().await;
        end.await
            .map_err(|code| failed(&format!("list `{prefix}`"), code))?;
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
                        .map_err(|code| failed(&format!("open `{path}`"), code))?;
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
    use super::*;

    /// Returns the file `path` with `contents`.
    fn file(path: &str, contents: &str) -> (String, Vec<u8>) {
        (path.to_owned(), contents.as_bytes().to_vec())
    }

    #[test]
    fn an_unchanged_file_is_not_written() {
        let secrets = Secrets {
            files: BTreeMap::from([file("resend-key", "re_1")]),
            tokens: BTreeMap::new(),
        };
        let present = BTreeMap::from([file("resend-key", "re_1")]);
        assert_eq!(plan(&secrets, &present).ok(), Some(Plan::default()));
    }

    #[test]
    fn a_file_not_sealed_is_removed_and_a_token_file_is_kept() {
        let token = "buckets/backup/token";
        let secrets = Secrets {
            files: BTreeMap::from([file("resend-key", "re_2")]),
            tokens: BTreeMap::from([(token.to_owned(), "audience".to_owned())]),
        };
        let present = BTreeMap::from([
            file("resend-key", "re_1"),
            file("stray", "stray"),
            file(token, "a token"),
        ]);
        let plan = plan(&secrets, &present).expect("a plan");
        assert_eq!(plan.writes, BTreeMap::from([file("resend-key", "re_2")]));
        assert_eq!(plan.removals, BTreeSet::from(["stray".to_owned()]));
    }

    #[test]
    fn a_path_that_leaves_the_directory_is_refused() {
        for path in ["../etc/passwd", "a//b", ".hidden", ""] {
            let secrets = Secrets {
                files: BTreeMap::from([file(path, "x")]),
                tokens: BTreeMap::new(),
            };
            let refused = plan(&secrets, &BTreeMap::new());
            assert!(matches!(refused, Err(Error::Invalid { .. })), "{path}");
        }
    }
}
