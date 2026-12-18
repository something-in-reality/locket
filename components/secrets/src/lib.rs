//! `secrets`: the opener, which writes the host's secrets as files for the host's services and
//! users.
//!
//! It exports `locket:secrets/opener`, so the `locket` command passes it, as its settings, each
//! secret that the host's modules read; the kernel opens each secret sealed to the host. Each time
//! it starts, it writes each setting as a file in the single directory it is granted, at the
//! setting's name, which is a relative path: a service's secret at `<name>`, a user's at
//! `<user>/<name>`. It writes a file only if its content differs from the setting's value, and
//! removes every other file in the directory (`plan`), so a run that changes no setting changes
//! no file. Each file is written completely before it is renamed to its final name.
//! The kernel restarts it when a declaration changes its settings, so the directory contains the
//! settings of the newest declaration.
//!
//! Its setting `TOKENS` lists the files in which it keeps fresh tokens, one line per file with
//! the file's path and the audience of its token. A bucket's services exchange the token with the
//! bucket's vendor (workload identity federation). It writes each token, then rewrites it every
//! `REFRESH`, with tokens signed by `locket:kernel/identity`; its grant lists each audience.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bindings::exports::wasi::cli::run::Guest;
use locket::config::store;
use locket::filesystem::failed;
use locket::identity;
use locket::schema::{Error, Result};
use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, ErrorCode, OpenFlags, PathFlags,
};

/// The setting that lists the token files, one line per file with its path and audience.
pub(crate) const TOKENS: &str = "tokens";

/// How often each token is rewritten: twice during its one-hour lifetime.
pub(crate) const REFRESH: Duration = Duration::from_secs(30 * 60);

/// How long to wait before requesting a token again after signing failed.
const AGAIN: Duration = Duration::from_secs(30);

/// Returns the token files listed in `setting`, each as its path and audience.
///
/// # Errors
///
/// Returns [`Error::Reject`] if a line is not a path followed by an audience, or if the path does
/// not name a file.
pub(crate) fn tokens(setting: &str) -> Result<Vec<(String, String)>> {
    setting
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (path, audience) = line.trim().split_once(' ').ok_or_else(|| {
                Error::Reject(format!("expected `<path> <audience>`, found `{line}`"))
            })?;
            file(path)?;
            Ok((path.to_owned(), audience.trim().to_owned()))
        })
        .collect()
}

/// The changes a run applies to the directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The files to write, keyed by path, with their content.
    pub(crate) writes: BTreeMap<String, String>,
    /// The paths of the files to remove.
    pub(crate) removals: BTreeSet<String>,
}

/// Returns the plan that writes `settings` into a directory containing the files `present`, keyed
/// by their path below the directory, with their content. Afterwards the directory contains a file
/// for each setting except the kernel's settings and [`TOKENS`], the token files `kept`, and no
/// other files. A setting whose file already contains its value is not written.
///
/// # Errors
///
/// Returns [`Error::Reject`] if a setting's name is not a relative path of plain names, that is,
/// if one of its components is empty, starts with `.`, or contains NUL.
pub(crate) fn plan(
    settings: impl IntoIterator<Item = (String, String)>,
    present: BTreeMap<String, Vec<u8>>,
    kept: &BTreeSet<String>,
) -> Result<Plan> {
    let settings: BTreeMap<String, String> = settings
        .into_iter()
        .filter(|(name, _)| !locket::schema::setting::is_kernels(name) && name != TOKENS)
        .map(|(name, value)| file(&name).map(|()| (name, value)))
        .collect::<Result<_>>()?;
    let removals = present
        .keys()
        .filter(|path| !settings.contains_key(*path) && !kept.contains(*path))
        .cloned()
        .collect();
    let writes = settings
        .into_iter()
        .filter(|(name, value)| present.get(name).map(Vec::as_slice) != Some(value.as_bytes()))
        .collect();
    Ok(Plan { writes, removals })
}

/// Checks that `name` is a relative path of plain names, so that a write to it cannot leave the
/// directory.
fn file(name: &str) -> Result<()> {
    let plain = |part: &str| !part.is_empty() && !part.starts_with('.') && !part.contains('\0');
    if name.split('/').all(plain) {
        Ok(())
    } else {
        Err(Error::Reject(format!(
            "setting `{name}` does not name a file"
        )))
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
struct Secrets;

impl Guest for Secrets {
    async fn run() -> std::result::Result<(), ()> {
        let tokens = match store::get(TOKENS) {
            Ok(setting) => tokens(&setting.unwrap_or_default()),
            Err(error) => Err(Error::from(error)),
        };
        let tokens = tokens.map_err(|error| eprintln!("tokens not read: {error}"))?;
        let kept: BTreeSet<String> = tokens.iter().map(|(path, _)| path.clone()).collect();
        place(&kept)
            .await
            .map_err(|error| eprintln!("settings not placed: {error}"))?;
        if tokens.is_empty() {
            return Ok(());
        }
        loop {
            let wait = match refresh(&tokens).await {
                Ok(()) => REFRESH,
                Err(error) => {
                    eprintln!("tokens not written: {error}");
                    AGAIN
                }
            };
            locket::sleep(wait).await;
        }
    }
}

/// Writes a fresh token to each file in `tokens`.
async fn refresh(tokens: &[(String, String)]) -> Result<()> {
    let directory = directory()?;
    for (path, audience) in tokens {
        let token = identity::token(audience.clone()).await?;
        write(&directory, path, token.as_bytes()).await?;
    }
    Ok(())
}

/// Writes the settings to the directory, keeping the token files `kept`.
async fn place(kept: &BTreeSet<String>) -> Result<()> {
    let directory = directory()?;
    let plan = plan(store::get_all()?, files(&directory).await?, kept)?;
    for (name, value) in &plan.writes {
        write(&directory, name, value.as_bytes()).await?;
    }
    for name in plan.removals {
        let removed = directory.unlink_file_at(name.clone()).await;
        removed.map_err(|code| failed(&format!("remove `{name}`"), code))?;
    }
    Ok(())
}

/// Returns the single directory the component is granted.
fn directory() -> Result<Descriptor> {
    let mut granted = preopens::get_directories().into_iter();
    match (granted.next(), granted.next()) {
        (Some((directory, _)), None) => Ok(directory),
        _ => Err(Error::Reject(
            "expected exactly one granted directory".into(),
        )),
    }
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

/// The wit-bindgen bindings for the world in `world.wit`, and the exports of [`Secrets`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Secrets;

    wit_bindgen::generate!({
        path: ["../../crates/locket/wit", "world.wit"],
        world: "locket:secrets-component/secrets",
        with: {
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:kernel/identity@3.0.0": ::locket::identity,
            "wasi:cli/run@0.3.2": generate,
            "locket:secrets/opener@1.0.0": generate,
        },
    });

    export!(Secrets with_types_in self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unchanged_setting_writes_no_file() {
        let settings = [("resend-key".to_owned(), "re_1".to_owned())];
        let present = BTreeMap::from([("resend-key".to_owned(), b"re_1".to_vec())]);
        assert_eq!(
            plan(settings, present, &BTreeSet::new()),
            Ok(Plan::default())
        );
    }
}
