//! `secrets`: the opener, which places its host's secrets as files for the host's services and
//! users.
//!
//! It exports `locket:secrets/opener`, so the `locket` command gives it, as its settings, each
//! secret its host's modules read, the kernel opening each sealed to the host. Run each time it
//! starts, it writes each setting as a file at the setting's name, a relative path, in the one
//! directory it is granted: a service's secret at `<name>`, a user's at `<user>/<name>`. It
//! writes only a file whose content differs from the setting's, and removes every other file
//! there ([`plan`]), so a run that changes no setting changes no file. A file is written whole
//! before it takes its name.
//! The kernel starts it again when a declaration changes its settings, so the directory holds
//! those of the newest.
//!
//! Its setting [`TOKENS`] names the files it keeps fresh tokens in, each a line of the file's
//! path and the audience of its token: a bucket's services exchange the token at the bucket's
//! vendor (workload identity federation). It writes each, then again each [`REFRESH`], as
//! `locket:identity` signs them for it; its grant names each audience.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bindings::exports::wasi::cli::run::Guest;
use locket::config::store;
use locket::filesystem::failed;
use locket::schema::{Error, Result};
use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, ErrorCode, OpenFlags, PathFlags,
};

/// The setting that names the files of tokens: a line of each file's path and its audience.
pub(crate) const TOKENS: &str = "tokens";

/// How often each token is written again: twice in its hour.
pub(crate) const REFRESH: Duration = Duration::from_secs(30 * 60);

/// The wait before a token not signed is asked for again.
const AGAIN: Duration = Duration::from_secs(30);

/// Returns the files of tokens `setting` names, each its path and its audience.
///
/// # Errors
///
/// Returns [`Error::Reject`] where a line is not a path and an audience, or the path names no
/// file.
pub(crate) fn tokens(setting: &str) -> Result<Vec<(String, String)>> {
    setting
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (path, audience) = line.trim().split_once(' ').ok_or_else(|| {
                Error::Reject(format!("`{line}` is no token's path and audience"))
            })?;
            file(path)?;
            Ok((path.to_owned(), audience.trim().to_owned()))
        })
        .collect()
}

/// What a run does to the directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Each file to write, by its path, and its content.
    pub(crate) writes: BTreeMap<String, String>,
    /// Each file to remove, by its path.
    pub(crate) removals: BTreeSet<String>,
}

/// Returns what places `settings` in a directory that holds the files `present`, each by its path
/// below the directory with its content: a file of each setting but the kernel's and
/// [`TOKENS`], the files of tokens `kept`, and no other. A setting whose file holds its value
/// already is not written.
///
/// # Errors
///
/// Returns [`Error::Reject`] where a setting's name is no relative path of plain names: one of
/// its names empty, beginning with `.`, or holding NUL.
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

/// Checks that `name` is a relative path of plain names, none of which a write passes out of the
/// directory through.
fn file(name: &str) -> Result<()> {
    let plain = |part: &str| !part.is_empty() && !part.starts_with('.') && !part.contains('\0');
    if name.split('/').all(plain) {
        Ok(())
    } else {
        Err(Error::Reject(format!("setting `{name}` names no file")))
    }
}

/// Returns the path a file is written at before it takes the path `name`: beside it, its name
/// preceded by `.` and followed by `.new`.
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
            sleep(wait).await;
        }
    }
}

/// Writes a fresh token in each file of `tokens`.
async fn refresh(tokens: &[(String, String)]) -> Result<()> {
    let directory = directory()?;
    for (path, audience) in tokens {
        let token = locket_identity::token(audience.clone()).await?;
        write(&directory, path, token.as_bytes()).await?;
    }
    Ok(())
}

/// Waits `duration` on `wasi:clocks`.
async fn sleep(duration: Duration) {
    let nanoseconds = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
}

/// Places the settings in the directory, keeping the files of tokens `kept`.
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

/// Returns the one directory the component is granted.
fn directory() -> Result<Descriptor> {
    let mut granted = preopens::get_directories().into_iter();
    match (granted.next(), granted.next()) {
        (Some((directory, _)), None) => Ok(directory),
        _ => Err(Error::Reject("granted no one directory".into())),
    }
}

/// Returns each file `directory` holds, in it or in a directory below it, by its path, with its
/// content.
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

/// Returns the content of the file at the path `name` of `directory`.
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

/// Writes `content` as the file at the path `name` of `directory`, each directory above it made
/// where it is absent: under [`written`]'s path first, then renamed.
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
        return Err(Error::Retry(format!("`{name}` was not written whole")));
    }
    drop(file);
    directory
        .rename_at(written(name), directory, name.to_owned())
        .await
        .map_err(failed)
}

/// `locket:identity`, as the component imports it.
use bindings::locket::identity::identity as locket_identity;

/// wit-bindgen's bindings of the world in `world.wit`, and the exports of [`Secrets`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Secrets;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:secrets-component/secrets",
        with: {
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:identity/identity@1.0.0": generate,
            "wasi:cli/run@0.3.2": generate,
            "locket:secrets/opener@1.0.0": generate,
        },
    });

    export!(Secrets with_types_in self);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(names: &[(&str, &str)]) -> Vec<(String, String)> {
        names
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    /// Returns the files `files`, each by its path with its content.
    fn present(files: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
        files
            .iter()
            .map(|&(path, content)| (path.to_owned(), content.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn each_setting_is_a_file_at_its_path_and_every_other_file_is_removed() {
        let present = present(&[
            ("old", "x"),
            (".token.new", "re_12"),
            ("dyl/netrc", "machine"),
        ]);
        let plan = plan(
            settings(&[
                ("token", "re_123"),
                ("greeting", "hello"),
                ("dyl/git-token", "ghp_1"),
            ]),
            present,
            &BTreeSet::new(),
        );
        let expected = Plan {
            writes: settings(&[
                ("dyl/git-token", "ghp_1"),
                ("greeting", "hello"),
                ("token", "re_123"),
            ])
            .into_iter()
            .collect(),
            removals: [
                ".token.new".to_owned(),
                "dyl/netrc".to_owned(),
                "old".to_owned(),
            ]
            .into(),
        };
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn a_file_that_holds_its_setting_s_value_is_not_written_and_one_that_differs_is() {
        let present = present(&[("token", "re_123"), ("dyl/git-token", "ghp_0")]);
        let plan = plan(
            settings(&[("token", "re_123"), ("dyl/git-token", "ghp_1")]),
            present,
            &BTreeSet::new(),
        );
        let expected = Plan {
            writes: settings(&[("dyl/git-token", "ghp_1")])
                .into_iter()
                .collect(),
            removals: BTreeSet::new(),
        };
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn a_run_that_changes_no_setting_changes_no_file() {
        let given = settings(&[("token", "re_123"), ("dyl/git-token", "ghp_1")]);
        let present = present(&[("token", "re_123"), ("dyl/git-token", "ghp_1")]);
        assert_eq!(plan(given, present, &BTreeSet::new()), Ok(Plan::default()));
    }

    #[test]
    fn a_file_is_written_beside_its_path_first() {
        assert_eq!(written("token"), ".token.new");
        assert_eq!(written("dyl/git-token"), "dyl/.git-token.new");
    }

    #[test]
    fn the_kernel_s_settings_are_no_files() {
        let given = settings(&[
            ("locket", "test"),
            ("host", "edge"),
            ("key", "00"),
            ("a", "b"),
        ]);
        let plan = plan(given, present(&[("host", "edge")]), &BTreeSet::new()).expect("a plan");
        assert_eq!(plan.writes.keys().collect::<Vec<_>>(), ["a"]);
        assert_eq!(plan.removals, ["host".to_owned()].into());
    }

    #[test]
    fn a_setting_whose_name_is_no_relative_path_of_plain_names_is_refused() {
        for name in [
            "", ".", "..", ".hidden", "a/", "/a", "a//b", "a/../b", "a/.b", "a\0b",
        ] {
            let refused = plan(settings(&[(name, "v")]), BTreeMap::new(), &BTreeSet::new());
            assert!(matches!(refused, Err(Error::Reject(_))), "{name:?}");
        }
    }

    // A file of a token is kept, and the setting that names it is no file.
    #[test]
    fn a_file_of_a_token_is_kept_and_its_setting_is_no_file() {
        let kept: BTreeSet<String> = ["buckets/backup/token".to_owned()].into();
        let present = present(&[("buckets/backup/token", "eyJ")]);
        let given = settings(&[(TOKENS, "buckets/backup/token //iam.googleapis.com/x")]);
        assert_eq!(plan(given, present, &kept), Ok(Plan::default()));
    }

    // A line of the setting of tokens is a file's path and its audience.
    #[test]
    fn each_token_is_a_path_and_an_audience() {
        assert_eq!(
            tokens("buckets/backup/token aud\n\n"),
            Ok(vec![("buckets/backup/token".to_owned(), "aud".to_owned())])
        );
        assert!(tokens("../token aud").is_err());
        assert!(tokens("token").is_err());
    }
}
