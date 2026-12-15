//! Access to the host's nix store through `nix-store`, used by `locket:nix/store` to read it and
//! by `locket:nix/copy` to add to it, and fetching paths through another host's store
//! ([`fetch`]).
//!
//! A builder's `nix` component exports `locket:nix/store` using [`requisites`], [`missing`] and
//! [`export`], and `locket:nix/copy` using [`import`]. A host fetches the paths it lacks first
//! from nix's own substituters ([`substitute`]), then the rest from the store that
//! `locket:nix/store` connects to, in the format `nix-store --export` writes.
//! A component keeps the paths it needs as links in [`ROOTS`] ([`root`], [`roots`], [`unroot`]),
//! each named by the component's prefix and the path's hash part.

use locket::filesystem::{directory, failed};
use locket::proc::proc::Command;
use locket::schema::nix::StorePath;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wit_bindgen::{JoinHandle, StreamReader};

use crate::log::{Child, output};
use crate::{Error, Result};

#[allow(
    unsafe_code,
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    clippy::all,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:nix-store;

            world nix-store {
                import locket:nix/store@3.0.0;
            }
        "#,
        path: ["../locket/wit/component.wit", "../locket/wit/nix.wit"],
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:nix/store@3.0.0": generate,
        },
    });
}

/// The wit-bindgen bindings for calling `locket:nix/store` from a component that imports it.
pub use bindings::locket::nix;

/// The program that queries, exports and imports the store.
pub const NIX_STORE: &str = "nix-store";

/// The directory of nix's GC roots. The grant of a component that adds roots names it.
pub const GCROOTS: &str = "/nix/var/nix/gcroots";

/// The name of the directory in [`GCROOTS`] that contains locket's roots.
const LOCKET: &str = "locket";

/// The directory of locket's roots, with one link per kept store path.
pub const ROOTS: &str = "/nix/var/nix/gcroots/locket";

/// The maximum number of paths passed to one command.
const BATCH: usize = 1024;

/// Returns the command that runs [`NIX_STORE`] with `arguments`, with the log written as
/// `internal-json`, which a [`Child`] reads.
pub fn nix_store(arguments: impl IntoIterator<Item = String>) -> Command {
    let options = ["--log-format", "internal-json"].map(str::to_owned);
    Command::new(NIX_STORE, options.into_iter().chain(arguments))
}

/// Returns the command that performs `operation` on `paths`.
fn on(operation: &[&str], paths: &[StorePath]) -> Command {
    let operation = operation.iter().map(|&word| word.to_owned());
    nix_store(operation.chain(paths.iter().map(ToString::to_string)))
}

/// Parses the store paths printed in `stdout`, one per line.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a line that is not a store path.
pub fn paths(stdout: &[u8]) -> Result<Vec<StorePath>> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.parse().map_err(|_| Error::Invalid {
                what: "store path",
                value: line.to_owned(),
            })
        })
        .collect()
}

/// Returns the closure of `paths`: each path and every path it refers to, directly or
/// indirectly, without duplicates.
///
/// # Errors
///
/// Returns the error of `nix-store --query --requisites`, which is [`Error::Exited`] for a path
/// not in the store.
pub async fn requisites(paths: &[StorePath]) -> Result<Vec<StorePath>> {
    let mut closure = Vec::new();
    for batch in paths.chunks(BATCH) {
        let printed = output(on(&["--query", "--requisites"], batch)).await?;
        closure.extend(self::paths(&printed)?);
    }
    let mut seen = std::collections::BTreeSet::new();
    closure.retain(|path| seen.insert(path.clone()));
    Ok(closure)
}

/// Returns the paths in `paths` that are not in the store.
///
/// # Errors
///
/// Returns the error of `nix-store --check-validity --print-invalid`.
pub async fn missing(paths: &[StorePath]) -> Result<Vec<StorePath>> {
    let mut missing = Vec::new();
    for batch in paths.chunks(BATCH) {
        let printed = output(on(&["--check-validity", "--print-invalid"], batch)).await?;
        missing.extend(self::paths(&printed)?);
    }
    Ok(missing)
}

/// Substitutes the paths in `paths` that nix's own substituters have, each with its closure, and
/// skips the rest.
///
/// # Errors
///
/// Returns the error of `nix-store --realise --ignore-unknown`.
pub async fn substitute(paths: &[StorePath]) -> Result<()> {
    for batch in paths.chunks(BATCH) {
        output(on(&["--realise", "--ignore-unknown"], batch)).await?;
    }
    Ok(())
}

/// Returns `paths` in the format `nix-store --export` writes, each after the paths it refers to,
/// and the program writing them, which the caller must wait for.
///
/// # Errors
///
/// Returns the error of starting `nix-store --export`.
pub async fn export(paths: &[StorePath]) -> Result<(StreamReader<u8>, Child)> {
    let (child, stdout) = Child::start(on(&["--export"], paths)).await?;
    Ok((stdout, child))
}

/// Adds each store object in `content`, written by `nix-store --export`, that is not already in
/// the store.
///
/// # Errors
///
/// Returns the error of `nix-store --import`, which is [`Error::Exited`] if `content` ends before
/// its last object, or an object refers to a path not in the store.
pub async fn import(content: StreamReader<u8>) -> Result<()> {
    let (child, stdout) = Child::fed(nix_store(["--import".to_owned()]), content).await?;
    let printed: JoinHandle<Vec<u8>> = wit_bindgen::spawn_local(stdout.collect());
    child.wait().await?;
    drop(printed.await);
    Ok(())
}

/// Adds `paths` and their closures to the host's store, for the declaration of `serial`. Paths
/// that nix's own substituters have are substituted, and the rest are exported by the store that
/// `locket:nix/store` connects to.
///
/// # Errors
///
/// Returns the remote store's rejection, which ends the fetch; [`Error::Locket`] with
/// [`Retry`](locket::schema::Error::Retry) if the remote store cannot respond now or its export
/// ends with `retry`; and [`Error::Fetch`] if the host's store fails to add the fetched paths.
/// Every error except the rejection is transient.
pub async fn fetch(serial: u64, paths: &[StorePath]) -> Result<()> {
    let local = |error: Error| match error {
        error @ Error::Locket(_) => error,
        error => Error::Fetch(Box::new(error)),
    };
    let lacking = missing(paths).await.map_err(local)?;
    if lacking.is_empty() {
        return Ok(());
    }
    let closure = nix::store::requisites(serial, strings(&lacking)).await;
    let closure = closure.map_err(locket::schema::Error::from)?;
    let closure: Vec<StorePath> = closure
        .iter()
        .map(|path| {
            path.parse().map_err(|_| Error::Invalid {
                what: "store path",
                value: path.clone(),
            })
        })
        .collect::<Result<_>>()?;
    let lacking = missing(&closure).await.map_err(local)?;
    substitute(&lacking).await.map_err(local)?;
    let rest = missing(&lacking).await.map_err(local)?;
    if rest.is_empty() {
        return Ok(());
    }
    let exported = nix::store::export(serial, strings(&rest)).await;
    let (content, end) = exported.map_err(locket::schema::Error::from)?;
    let imported = import(content).await;
    end.await.map_err(locket::schema::Error::from)?;
    imported.map_err(local)
}

/// Returns `paths` as strings, the form `locket:nix/store` uses.
fn strings(paths: &[StorePath]) -> Vec<String> {
    paths.iter().map(ToString::to_string).collect()
}

/// Adds `path` as a root, the link `name` in [`ROOTS`], so nix's garbage collector keeps it and
/// its closure.
///
/// # Errors
///
/// Returns the error of creating [`ROOTS`] if it does not exist, and the error of
/// `nix-store --realise --add-root`.
pub async fn root(name: &str, path: &StorePath) -> Result<()> {
    match directory(GCROOTS)?
        .create_directory_at(LOCKET.to_owned())
        .await
    {
        Ok(()) | Err(ErrorCode::Exist) => {}
        Err(code) => return Err(failed(&format!("make `{ROOTS}`"), code).into()),
    }
    let link = format!("{ROOTS}/{name}");
    output(on(
        &["--realise", "--add-root", &link],
        std::slice::from_ref(path),
    ))
    .await?;
    Ok(())
}

/// Returns the name of each link in [`ROOTS`], or an empty list if it does not exist.
///
/// # Errors
///
/// Returns the error of reading [`ROOTS`].
pub async fn roots() -> Result<Vec<String>> {
    let Some(roots) = opened().await? else {
        return Ok(Vec::new());
    };
    let (listed, end) = roots.read_directory();
    let listed = listed.collect().await;
    end.await
        .map_err(|code| failed(&format!("read `{ROOTS}`"), code))?;
    Ok(listed.into_iter().map(|entry| entry.name).collect())
}

/// Removes the link `name` from [`ROOTS`], so nix's garbage collector may delete the path it
/// kept.
///
/// # Errors
///
/// Returns the error of removing the link. A missing link is not an error.
pub async fn unroot(name: &str) -> Result<()> {
    let Some(roots) = opened().await? else {
        return Ok(());
    };
    match roots.unlink_file_at(name.to_owned()).await {
        Ok(()) | Err(ErrorCode::NoEntry) => Ok(()),
        Err(code) => Err(failed(&format!("remove `{ROOTS}/{name}`"), code).into()),
    }
}

/// Updates the links in [`ROOTS`] named `<prefix>-<hash part>` to match `stated`. Adds a root
/// for each path in `stated` that has none, and removes each link with `prefix` that names no
/// path in `stated`.
///
/// # Errors
///
/// Returns the first error of [`root`], [`roots`] or [`unroot`].
pub async fn keep(prefix: &str, stated: &[StorePath]) -> Result<()> {
    let named = |path: &StorePath| format!("{prefix}-{}", path.hash_part());
    let held = roots().await?;
    for path in stated {
        if !held.contains(&named(path)) {
            root(&named(path), path).await?;
        }
    }
    let stated: std::collections::BTreeSet<String> = stated.iter().map(named).collect();
    let own = |name: &&String| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('-'))
    };
    for name in held
        .iter()
        .filter(own)
        .filter(|name| !stated.contains(*name))
    {
        unroot(name).await?;
    }
    Ok(())
}

/// Opens [`ROOTS`], or returns `None` if it does not exist.
async fn opened() -> Result<Option<Descriptor>> {
    let opened = directory(GCROOTS)?
        .open_at(
            PathFlags::empty(),
            LOCKET.to_owned(),
            OpenFlags::DIRECTORY,
            DescriptorFlags::READ | DescriptorFlags::MUTATE_DIRECTORY,
        )
        .await;
    match opened {
        Ok(roots) => Ok(Some(roots)),
        Err(ErrorCode::NoEntry) => Ok(None),
        Err(code) => Err(failed(&format!("open `{ROOTS}`"), code).into()),
    }
}
