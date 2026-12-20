//! Access to the host's nix store through `nix-store`, which a builder's `nix` serves as
//! `locket:nix/cache` and `locket:nix/copy`; fetching paths through a builder's cache
//! ([`fetch`]); and the links that act as GC roots for the paths a component keeps.
//!
//! A builder describes each path it holds by the store's own registration of it
//! ([`registrations`]), signed, and serves its NAR ([`dump`]). A host fetches the paths it lacks
//! first from nix's own substituters ([`substitute`]), then the rest from its builder's cache:
//! it follows the narinfos of what it lacks through their references, writes the NARs it lacks
//! to a [`Cache`], and adds them with `nix copy`, which checks each narinfo's signature against
//! the builders' keys. A component keeps the paths it needs as links in [`ROOTS`] ([`root`],
//! [`roots`], [`unroot`]), each named by the component's prefix and the path's hash part.

use std::collections::{BTreeMap, BTreeSet};

use locket::filesystem::{directory, failed};
use locket::proc::Command;
use locket::schema::nix::StorePath;
use locket::schema::nix::narinfo::{CacheKey, NarInfo};
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wit_bindgen::StreamReader;

use crate::cache::Cache;
use crate::log::{Child, output};
use crate::{Error, Result};

#[expect(
    missing_docs,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:nix-cache;

            world nix-cache {
                import locket:nix/cache@4.1.0;
            }
        "#,
        path: ["../locket/wit"],
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:nix/cache@4.1.0": generate,
        },
    });
}

/// The wit-bindgen bindings for calling `locket:nix/cache` from a component that imports it.
pub use bindings::locket::nix;

/// The program that queries the store, dumps its paths and adds roots.
pub const NIX_STORE: &str = "nix-store";

/// The directory of nix's GC roots, which a component granted `unsafe` adds roots to.
pub const GCROOTS: &str = "/nix/var/nix/gcroots";

/// The name of the directory in [`GCROOTS`] that contains locket's roots.
const LOCKET: &str = "locket";

/// The directory of locket's roots, with one link per kept store path.
pub const ROOTS: &str = "/nix/var/nix/gcroots/locket";

/// The name of the [`Cache`] a host fetches through.
const FETCH: &str = "fetch";

/// The maximum number of paths passed to one command.
const BATCH: usize = 1024;

/// Returns the command that runs [`NIX_STORE`] with `arguments`, with the log written as
/// `internal-json`, which a [`Child`] reads.
pub fn nix_store(arguments: impl IntoIterator<Item = impl Into<String>>) -> Command {
    let options = ["--log-format", "internal-json"].map(String::from);
    let arguments = arguments.into_iter().map(Into::into);
    Command::new(NIX_STORE, options.into_iter().chain(arguments))
}

/// Returns the command that performs `operation` on `paths`.
fn on(operation: &[&str], paths: &[StorePath]) -> Command {
    let operation = operation.iter().copied().map(String::from);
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

/// Returns the narinfo of each path of `paths`, which must be in the store, as the store
/// registers it: its NAR uncompressed, and no signature.
///
/// # Errors
///
/// Returns the error of `nix-store --dump-db`, which is [`Error::Exited`] for a path not in the
/// store, and [`Error::Invalid`] if its output does not parse.
pub async fn registrations(paths: &[StorePath]) -> Result<Vec<NarInfo>> {
    let mut registered = Vec::new();
    for batch in paths.chunks(BATCH) {
        let printed = output(on(&["--dump-db"], batch)).await?;
        let printed = String::from_utf8_lossy(&printed);
        let parsed = NarInfo::registrations(&printed).map_err(|_| Error::Invalid {
            what: "registration",
            value: printed.clone().into_owned(),
        })?;
        registered.extend(parsed);
    }
    Ok(registered)
}

/// Returns the NAR of `path`, as `nix-store --dump` writes it, and the program writing it, which
/// the caller must wait for.
///
/// # Errors
///
/// Returns the error of starting `nix-store --dump`.
pub async fn dump(path: &StorePath) -> Result<(StreamReader<u8>, Child)> {
    let (child, stdout) = Child::start(on(&["--dump"], std::slice::from_ref(path))).await?;
    Ok((stdout, child))
}

/// Adds `paths` and their closures to the host's store, for the declaration of `serial`. Paths
/// that nix's own substituters have are substituted. For the rest, the host follows the
/// narinfos of the builder's cache that `locket:nix/cache` connects to, from each path it lacks
/// through the references to the paths it lacks, checking each as it is read as `nix copy`
/// will; writes those narinfos and their NARs to a [`Cache`]; and adds them with `nix copy`,
/// trusting signatures by `keys` alone.
///
/// # Errors
///
/// Returns the builder's rejection or [`Error::Uncached`] for a path it has no narinfo of, which
/// end the fetch; [`Error::Locket`] with [`Retry`](locket::schema::Error::Retry) if the builder
/// cannot respond now or a NAR ends with `retry`; [`Error::Invalid`] for a narinfo that does not
/// parse or names another path; [`Error::Unsigned`] for a narinfo that is not content-addressed
/// and has no signature by one of `keys`; and [`Error::Fetch`] if the host's store fails
/// otherwise: a program of nix, `nix copy` included, fails or does not start, or a file of the
/// cache cannot be written. Every error except the rejection, [`Error::Uncached`],
/// [`Error::Invalid`] and [`Error::Unsigned`] is transient.
pub async fn fetch(serial: u64, paths: &[StorePath], keys: &[CacheKey]) -> Result<()> {
    let local = |error: Error| Error::Fetch(Box::new(error));
    let lacking = missing(paths).await.map_err(local)?;
    if lacking.is_empty() {
        return Ok(());
    }
    substitute(&lacking).await.map_err(local)?;
    let lacking = missing(&lacking).await.map_err(local)?;
    if lacking.is_empty() {
        return Ok(());
    }
    let narinfos = followed(serial, &lacking, keys).await?;
    let cache = Cache::create(FETCH).await.map_err(local)?;
    for narinfo in narinfos.values() {
        let (nar, end) = nix::cache::nar(narinfo.path.to_string()).await?;
        let added = cache.add(narinfo, nar).await;
        end.await?;
        added.map_err(local)?;
    }
    let copied = cache.copy(&lacking, keys).await;
    let removed = cache.remove().await;
    copied.map_err(local)?;
    removed.map_err(local)
}

/// Returns the narinfo of each path of `lacking`, and of each path one of them refers to,
/// directly or not, that the store lacks, as the builder's cache serves them for the declaration
/// of `serial`, each signed by one of `keys` unless it is content-addressed ([`signed`]).
///
/// # Errors
///
/// As [`fetch`].
async fn followed(
    serial: u64,
    lacking: &[StorePath],
    keys: &[CacheKey],
) -> Result<BTreeMap<StorePath, NarInfo>> {
    let mut narinfos = BTreeMap::new();
    let mut next = lacking.to_vec();
    while !next.is_empty() {
        let mut referred = BTreeSet::new();
        for path in next {
            let served = nix::cache::narinfo(serial, path.to_string()).await?;
            let served = served.ok_or_else(|| Error::Uncached(path.clone()))?;
            let narinfo: NarInfo = (served.parse().ok())
                .filter(|narinfo: &NarInfo| narinfo.path == path)
                .ok_or_else(|| Error::Invalid {
                    what: "narinfo",
                    value: served.clone(),
                })?;
            signed(&narinfo, keys)?;
            referred.extend(narinfo.references.iter().cloned());
            narinfos.insert(path, narinfo);
        }
        let unread: Vec<StorePath> = (referred.into_iter())
            .filter(|path| !narinfos.contains_key(path))
            .collect();
        next = missing(&unread)
            .await
            .map_err(|error| Error::Fetch(Box::new(error)))?;
    }
    Ok(narinfos)
}

/// Checks that `nix copy`, trusting `keys` alone, accepts `narinfo` as signed: that it is
/// content-addressed, or a signature by one of `keys` verifies.
///
/// # Errors
///
/// Returns [`Error::Unsigned`] where it does not.
fn signed(narinfo: &NarInfo, keys: &[CacheKey]) -> Result<()> {
    if narinfo.ca.is_some() || keys.iter().any(|key| narinfo.verifies(key)) {
        Ok(())
    } else {
        Err(Error::Unsigned(narinfo.path.clone()))
    }
}

/// Adds `path` as a root, the link `name` in [`ROOTS`], so nix's garbage collector keeps it and
/// its closure.
///
/// # Errors
///
/// Returns the error of creating [`ROOTS`] if it does not exist, and the error of
/// `nix-store --realise --add-root`.
pub async fn root(name: &str, path: &StorePath) -> Result<()> {
    match directory(GCROOTS)
        .await?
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

/// Updates the links in [`ROOTS`] named `<prefix>-<hash part>` to match `kept`. Adds a root
/// for each path in `kept` that has none, and removes each link with `prefix` that names no
/// path in `kept`.
///
/// # Errors
///
/// Returns the first error of [`root`], [`roots`] or [`unroot`].
pub async fn keep(prefix: &str, kept: &[StorePath]) -> Result<()> {
    let named = |path: &StorePath| format!("{prefix}-{}", path.hash_part());
    let rooted = roots().await?;
    for path in kept {
        if !rooted.contains(&named(path)) {
            root(&named(path), path).await?;
        }
    }
    let kept: BTreeSet<String> = kept.iter().map(named).collect();
    let own = |name: &&String| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('-'))
    };
    for name in rooted
        .iter()
        .filter(own)
        .filter(|name| !kept.contains(*name))
    {
        unroot(name).await?;
    }
    Ok(())
}

/// Opens [`ROOTS`], or returns `None` if it does not exist.
async fn opened() -> Result<Option<Descriptor>> {
    let opened = directory(GCROOTS)
        .await?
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

#[cfg(test)]
mod tests {
    use locket::schema::nix::narinfo::Hash;
    use locket::schema::test::path;

    use super::*;

    #[test]
    fn a_fetched_narinfo_is_refused_unless_signed_by_a_trusted_key_or_content_addressed() {
        let (trusted, other) = ([1; 32], [2; 32]);
        let keys = [CacheKey::of("test-guest".to_owned(), &trusted)];
        let unsigned = NarInfo::uncompressed(path("site"), Hash([0; 32]), 1, BTreeSet::new(), None);
        let signed_by = |secret: &[u8; 32]| {
            let mut narinfo = unsigned.clone();
            narinfo.sign("test-guest", secret);
            narinfo
        };
        let addressed = NarInfo {
            ca: Some(format!("fixed:r:sha256:{}", Hash([0; 32]).base32())),
            ..unsigned.clone()
        };
        assert!(signed(&signed_by(&trusted), &keys).is_ok());
        assert!(signed(&addressed, &keys).is_ok());
        let refused = |narinfo: &NarInfo| matches!(signed(narinfo, &keys), Err(Error::Unsigned(_)));
        assert!(refused(&unsigned));
        assert!(refused(&signed_by(&other)));
    }
}
