//! `secrets`: places its host's settings as files for the host's services.
//!
//! Run each time it starts, it writes each of its settings as a file of the setting's name in the
//! one directory it is granted, a sealed setting as the kernel opened it, and removes every other
//! file there ([`plan`]). A file is written whole before it takes its name. The kernel starts it
//! again when a declaration changes its settings, so the directory holds those of the newest.

use std::collections::{BTreeMap, BTreeSet};

use bindings::exports::wasi::cli::run::Guest;
use locket::guest::config::store;
use locket::guest::filesystem::failed;
use locket::{Error, Result};
use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, OpenFlags, PathFlags,
};

/// What a run does to the directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Each file to write, by name, and its content.
    pub writes: BTreeMap<String, String>,
    /// Each file to remove.
    pub removals: BTreeSet<String>,
}

/// Returns what places `settings` in a directory that holds the files `present`: a file of each
/// setting but the kernel's, and no other.
///
/// # Errors
///
/// Returns [`Error::Reject`] where a setting's name is no file's: empty, `..`, beginning with `.`,
/// or holding `/` or NUL.
pub fn plan(
    settings: impl IntoIterator<Item = (String, String)>,
    present: impl IntoIterator<Item = String>,
) -> Result<Plan> {
    let writes: BTreeMap<String, String> = settings
        .into_iter()
        .filter(|(name, _)| !locket::setting::is_kernels(name))
        .map(|(name, value)| file(&name).map(|()| (name, value)))
        .collect::<Result<_>>()?;
    let removals = present
        .into_iter()
        .filter(|name| !writes.contains_key(name))
        .collect();
    Ok(Plan { writes, removals })
}

/// Checks that `name` names a file of the directory itself, and none a write passes through.
fn file(name: &str) -> Result<()> {
    let plain = !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\0']);
    if plain {
        Ok(())
    } else {
        Err(Error::Reject(format!("setting `{name}` names no file")))
    }
}

/// Returns the name a file is written under before it takes `name`.
fn written(name: &str) -> String {
    format!(".{name}.new")
}

/// The component: it exports `wasi:cli/run`.
struct Secrets;

impl Guest for Secrets {
    async fn run() -> std::result::Result<(), ()> {
        place()
            .await
            .map_err(|error| eprintln!("settings not placed: {error}"))
    }
}

/// Places the settings in the directory.
async fn place() -> Result<()> {
    let directory = directory()?;
    let plan = plan(store::get_all()?, files(&directory).await?)?;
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

/// Returns the names of the files `directory` holds.
async fn files(directory: &Descriptor) -> Result<Vec<String>> {
    let (entries, end) = directory.read_directory();
    let entries = entries.collect().await;
    end.await
        .map_err(|code| failed("list the directory", code))?;
    Ok(entries
        .into_iter()
        .filter(|entry| matches!(entry.type_, DescriptorType::RegularFile))
        .map(|entry| entry.name)
        .collect())
}

/// Writes `content` as the file `name` of `directory`: under [`written`]'s name first, then
/// renamed.
async fn write(directory: &Descriptor, name: &str, content: &[u8]) -> Result<()> {
    let failed = |code| failed(&format!("write `{name}`"), code);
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

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Secrets`].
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
            "wasi:config/store@0.2.0-rc.1": ::locket::guest::config::store,
            "wasi:cli/run@0.3.2": generate,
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

    #[test]
    fn each_setting_is_a_file_and_every_other_file_is_removed() {
        let present = [
            "token".to_owned(),
            "old".to_owned(),
            ".token.new".to_owned(),
        ];
        let plan = plan(
            settings(&[("token", "re_123"), ("greeting", "hello")]),
            present,
        );
        let expected = Plan {
            writes: settings(&[("greeting", "hello"), ("token", "re_123")])
                .into_iter()
                .collect(),
            removals: [".token.new".to_owned(), "old".to_owned()].into(),
        };
        assert_eq!(plan, Ok(expected));
    }

    #[test]
    fn the_kernel_s_settings_are_no_files() {
        let given = settings(&[
            ("locket", "test"),
            ("host", "edge"),
            ("key", "00"),
            ("a", "b"),
        ]);
        let plan = plan(given, ["host".to_owned()]).expect("a plan");
        assert_eq!(plan.writes.keys().collect::<Vec<_>>(), ["a"]);
        assert_eq!(plan.removals, ["host".to_owned()].into());
    }

    #[test]
    fn a_setting_whose_name_is_no_file_s_is_refused() {
        for name in ["", ".", "..", ".hidden", "a/b", "a\0b"] {
            let refused = plan(settings(&[(name, "v")]), []);
            assert!(matches!(refused, Err(Error::Reject(_))), "{name:?}");
        }
    }
}
