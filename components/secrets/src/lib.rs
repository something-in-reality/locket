//! `secrets`: the opener, which writes the host's secrets as files for the host's services and
//! users.
//!
//! It exports `locket:secrets/opener`, so the `locket` command seals to it, as the item
//! [`ITEM`], the host's sealed files ([`Secrets`](sealed::Secrets)), which it opens through
//! `locket:kernel/identity`. Each time it starts, it writes each file in `/run/secrets`, which
//! its grant `unsafe` reaches below `/`, at its path: a service's secret at `<name>`, a user's at
//! `<user>/<name>`. It writes a file only if its content differs, and removes every other file
//! in the directory but the token files (`plan`), so a run that changes no file changes nothing.
//! Each file is written completely before it is renamed to its final name. The kernel replaces
//! it when a declaration changes its items, so the directory contains the files of the newest
//! declaration.
//!
//! It keeps each token file of the item fresh: a bucket's services exchange the token with the
//! bucket's vendor (workload identity federation). It writes each token, then rewrites it every
//! `REFRESH`, with tokens signed by `locket:kernel/identity`; a failed write is retried with
//! backoff ([`locket::retry`]).

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::time::Duration;

use bindings::exports::wasi::cli::run::Guest;
use locket::filesystem::failed;
use locket::identity;
use locket::schema::secrets::{self as sealed, ITEM};
use locket::schema::{Error, Report, Result};
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, ErrorCode, OpenFlags, PathFlags,
};

/// The directory of the host's secrets, which the host's module reads as
/// `locket.secretsDirectory`.
pub(crate) const DIRECTORY: &str = "/run/secrets";

/// How often each token is rewritten: twice during its one-hour lifetime.
pub(crate) const REFRESH: Duration = Duration::from_secs(30 * 60);

/// The changes a run applies to the directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The files to write, keyed by path, with their content.
    pub(crate) writes: BTreeMap<String, Vec<u8>>,
    /// The paths of the files to remove.
    pub(crate) removals: BTreeSet<String>,
}

/// Returns the plan that writes the files of `secrets` into a directory containing the files
/// `present`, keyed by their path below the directory, with their content. Afterwards the
/// directory contains each file of `secrets`, its token files, and no other files. A file that
/// already has its content is not written.
///
/// # Errors
///
/// Returns [`Error::Reject`] if a path of a file or a token file is not a relative path of plain
/// names, that is, if one of its components is empty, starts with `.`, or contains NUL.
pub(crate) fn plan(secrets: &sealed::Secrets, present: &BTreeMap<String, Vec<u8>>) -> Result<Plan> {
    let mut paths = secrets.files.keys().chain(secrets.tokens.keys());
    paths.try_for_each(|path| file(path))?;
    let kept =
        |path: &String| secrets.files.contains_key(path) || secrets.tokens.contains_key(path);
    let removals = present.keys().filter(|path| !kept(path)).cloned().collect();
    let writes = (secrets.files.iter())
        .filter(|(path, content)| present.get(*path) != Some(*content))
        .map(|(path, content)| (path.clone(), content.clone()))
        .collect();
    Ok(Plan { writes, removals })
}

/// Checks that `path` is a relative path of plain names, so that a write to it cannot leave the
/// directory.
fn file(path: &str) -> Result<()> {
    let plain = |part: &str| !part.is_empty() && !part.starts_with('.') && !part.contains('\0');
    if path.split('/').all(plain) {
        Ok(())
    } else {
        Err(Error::Reject(format!("`{path}` does not name a file")))
    }
}

/// Returns the temporary path at which a file is written before it is renamed to `name`. The
/// temporary file is in the same directory, with `.` prepended and `.new` appended to its name.
fn written(name: &str) -> String {
    match name.rsplit_once('/') {
        Some((directory, file)) => format!("{directory}/.{file}.new"),
        None => format!(".{name}.new"),
    }
}

/// The component: it exports `wasi:cli/run` and `locket:secrets/opener`.
struct Opener;

impl Guest for Opener {
    async fn run() -> std::result::Result<(), ()> {
        let placed = locket::retry("placing the host's secrets", Error::is_transient, place).await;
        let tokens = placed.map_err(|error| {
            eprintln!(
                "failed to place the host's secrets: {}",
                Report::new(&error)
            );
        })?;
        match refresh(&tokens).await {}
    }
}

/// Opens the host's item, writes its files to the directory, and returns its token files, each
/// by its path with its audience.
async fn place() -> Result<BTreeMap<String, String>> {
    let secrets = match identity::open(ITEM.to_owned()).await? {
        Some(opened) => locket::schema::decode(&opened)?,
        None => sealed::Secrets::default(),
    };
    let directory = locket::filesystem::directory(DIRECTORY).await?;
    let plan = plan(&secrets, &files(&directory).await?)?;
    for (name, content) in &plan.writes {
        write(&directory, name, content).await?;
    }
    for name in plan.removals {
        let removed = directory.unlink_file_at(name.clone()).await;
        removed.map_err(|code| failed(&format!("remove `{name}`"), code))?;
    }
    Ok(secrets.tokens)
}

/// Writes a fresh token to each file of `tokens` now and every [`REFRESH`]. A write that fails
/// transiently is retried with backoff.
async fn refresh(tokens: &BTreeMap<String, String>) -> Infallible {
    loop {
        if !tokens.is_empty() {
            let written = locket::retry("writing the tokens", Error::is_transient, || {
                write_tokens(tokens)
            });
            if let Err(error) = written.await {
                eprintln!("failed to write the tokens: {}", Report::new(&error));
            }
        }
        locket::sleep(REFRESH).await;
    }
}

/// Writes a fresh token to each file of `tokens`.
async fn write_tokens(tokens: &BTreeMap<String, String>) -> Result<()> {
    let directory = locket::filesystem::directory(DIRECTORY).await?;
    for (path, audience) in tokens {
        let token = identity::token(audience.clone()).await?;
        write(&directory, path, token.as_bytes()).await?;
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
                    let content = read(directory, &path).await?;
                    files.insert(path, content);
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

/// Returns the content of the file at path `name` in `directory`.
async fn read(directory: &Descriptor, name: &str) -> Result<Vec<u8>> {
    let failed = |code| failed(&format!("read `{name}`"), code);
    let file = directory
        .open_at(
            PathFlags::empty(),
            name.to_owned(),
            OpenFlags::empty(),
            DescriptorFlags::READ,
        )
        .await
        .map_err(failed)?;
    let (content, end) = file.read_via_stream(0);
    let content = content.collect().await;
    end.await.map_err(failed)?;
    Ok(content)
}

/// Writes `content` to the file at path `name` in `directory`, creating any missing parent
/// directories. The content is written to the path returned by [`written`] first, then renamed.
async fn write(directory: &Descriptor, name: &str, content: &[u8]) -> Result<()> {
    let failed = |code| failed(&format!("write `{name}`"), code);
    let parents = name.rsplit_once('/').map_or("", |(parents, _)| parents);
    let mut above = String::new();
    for part in parents.split('/').filter(|part| !part.is_empty()) {
        if !above.is_empty() {
            above.push('/');
        }
        above.push_str(part);
        match directory.create_directory_at(above.clone()).await {
            Ok(()) | Err(ErrorCode::Exist) => {}
            Err(code) => return Err(failed(code)),
        }
    }
    let flags = OpenFlags::CREATE | OpenFlags::TRUNCATE;
    let file = directory
        .open_at(
            PathFlags::empty(),
            written(name),
            flags,
            DescriptorFlags::WRITE,
        )
        .await
        .map_err(failed)?;
    let (mut stream, reader) = wasip3::wit_stream::new::<u8>();
    let done = file.write_via_stream(reader, 0);
    let content = content.to_vec();
    let fed = async move {
        let rest = stream.write_all(content).await;
        drop(stream);
        rest.is_empty()
    };
    let (whole, done) = futures::join!(fed, async { done.await });
    done.map_err(failed)?;
    if !whole {
        return Err(Error::Retry(format!("`{name}` was not fully written")));
    }
    drop(file);
    directory
        .rename_at(written(name), directory, name.to_owned())
        .await
        .map_err(failed)
}

/// The wit-bindgen bindings for the world in `world.wit`, and the exports of [`Opener`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Opener;

    wit_bindgen::generate!({
        path: ["../../crates/locket/wit", "world.wit"],
        world: "locket:secrets-component/secrets",
        with: {
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:kernel/identity@3.0.0": ::locket::identity,
            "wasi:cli/run@0.3.2": generate,
            "locket:secrets/opener@1.0.0": generate,
        },
    });

    export!(Opener with_types_in self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unchanged_file_is_not_written() {
        let secrets = sealed::Secrets {
            files: BTreeMap::from([("resend-key".to_owned(), b"re_1".to_vec())]),
            tokens: BTreeMap::new(),
        };
        let present = BTreeMap::from([("resend-key".to_owned(), b"re_1".to_vec())]);
        assert_eq!(plan(&secrets, &present), Ok(Plan::default()));
    }
}
