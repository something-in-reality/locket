//! The host's nix store through `nix-store`, as `locket:nix/store` reads and adds it, and what a
//! host fetches through another host's ([`fetch`]).
//!
//! A builder's `nix` exports `locket:nix/store` over [`requisites`], [`missing`], [`export`] and
//! [`import`]. A host fetches what it lacks first from nix's own substituters ([`substitute`]),
//! then the rest from the store `locket:nix/store` reaches, as `nix-store --export` writes it.
//! A component keeps what it must hold as links of [`ROOTS`] ([`root`], [`roots`], [`unroot`]),
//! each named by the component's prefix and the path's hash part.

use locket::filesystem::{directory, failed};
use locket::proc::proc::Command;
use locket::schema::nix::StorePath;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, ErrorCode, OpenFlags, PathFlags};
use wit_bindgen::{JoinHandle, StreamReader};

use crate::proc::{Child, command, output};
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
                import locket:nix/store@1.0.0;
            }
        "#,
        path: ["../locket/wit/component.wit", "../locket/wit/nix.wit"],
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:nix/store@1.0.0": generate,
        },
    });
}

/// wit-bindgen's bindings of `locket:nix/store`, as a component that imports it calls it.
pub use bindings::locket::nix;

/// The program that queries, exports and imports the store.
pub const NIX_STORE: &str = "nix-store";

/// The directory of nix's roots, which the grant of a component that roots names.
pub const GCROOTS: &str = "/nix/var/nix/gcroots";

/// The directory of [`GCROOTS`] that holds locket's roots, by its name there.
const LOCKET: &str = "locket";

/// The directory of locket's roots: a link per kept store path.
pub const ROOTS: &str = "/nix/var/nix/gcroots/locket";

/// The most paths one command names.
const BATCH: usize = 1024;

/// Returns the command that runs [`NIX_STORE`] with `arguments`, its log written as
/// `internal-json`, which a [`Child`] reads.
pub fn nix_store(arguments: impl IntoIterator<Item = String>) -> Command {
    let options = ["--log-format", "internal-json"].map(str::to_owned);
    command(NIX_STORE, options.into_iter().chain(arguments))
}

/// Returns the command of `operation` on `paths`.
fn on(operation: &[&str], paths: &[StorePath]) -> Command {
    let operation = operation.iter().map(|&word| word.to_owned());
    nix_store(operation.chain(paths.iter().map(ToString::to_string)))
}

/// Returns the store paths `stdout` prints, one per line.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a line that is no store path.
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

/// Returns the closure of `paths`: each path and every path it refers to, directly or not, each
/// once.
///
/// # Errors
///
/// Returns the error of `nix-store --query --requisites`: [`Error::Exited`] for a path the store
/// does not hold.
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

/// Returns those of `paths` the store does not hold.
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

/// Substitutes those of `paths` nix's own substituters hold, each with its closure, and passes
/// over the rest.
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

/// Returns `paths`, each after the paths it refers to, as `nix-store --export` writes them, and
/// the program writing them, which its caller waits for.
///
/// # Errors
///
/// Returns the error of starting `nix-store --export`.
pub async fn export(paths: &[StorePath]) -> Result<(StreamReader<u8>, Child)> {
    let (child, stdout) = Child::spawn(on(&["--export"], paths), None).await?;
    Ok((stdout, child))
}

/// Adds each store object of `content`, as `nix-store --export` wrote it, that the store does not
/// hold.
///
/// # Errors
///
/// Returns the error of `nix-store --import`: [`Error::Exited`] where `content` ends before its
/// last object, or one refers to a path the store does not hold.
pub async fn import(content: StreamReader<u8>) -> Result<()> {
    let (child, stdout) = Child::spawn(nix_store(["--import".to_owned()]), Some(content)).await?;
    let printed: JoinHandle<Vec<u8>> = wit_bindgen::spawn_local(stdout.collect());
    child.wait().await?;
    drop(printed.await);
    Ok(())
}

/// Brings `paths` and their closures into the host's store: what nix's own substituters hold
/// from them, and the rest from the store `locket:nix/store` reaches, as it exports them.
///
/// # Errors
///
/// Returns the reached store's refusal, which ends the fetch; [`Error::Locket`] with
/// [`Retry`](locket::schema::Error::Retry) where it does not answer now or its export ends with
/// `retry`; and [`Error::Unfetched`] where the host's store does not take what it fetches. Each
/// but the refusal is transient.
pub async fn fetch(paths: &[StorePath]) -> Result<()> {
    let local = |error: Error| match error {
        error @ Error::Locket(_) => error,
        error => Error::Unfetched(Box::new(error)),
    };
    let lacking = missing(paths).await.map_err(local)?;
    if lacking.is_empty() {
        return Ok(());
    }
    let closure = nix::store::requisites(strings(&lacking)).await;
    let closure = closure.map_err(locket::schema::Error::from)?;
    let closure: Vec<StorePath> = closure
        .iter()
        .map(|path| path.parse())
        .collect::<locket::schema::Result<_>>()?;
    let lacking = missing(&closure).await.map_err(local)?;
    substitute(&lacking).await.map_err(local)?;
    let rest = missing(&lacking).await.map_err(local)?;
    if rest.is_empty() {
        return Ok(());
    }
    let exported = nix::store::export(strings(&rest)).await;
    let (content, end) = exported.map_err(locket::schema::Error::from)?;
    let imported = import(content).await;
    end.await.map_err(locket::schema::Error::from)?;
    imported.map_err(local)
}

/// Returns `paths` as `locket:nix/store` carries them.
fn strings(paths: &[StorePath]) -> Vec<String> {
    paths.iter().map(ToString::to_string).collect()
}

/// Roots `path` as the link `name` of [`ROOTS`], so nix's collector keeps it and its closure.
///
/// # Errors
///
/// Returns the error of making [`ROOTS`] where it is absent, and of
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

/// Returns the name of each link of [`ROOTS`]; none where it is absent.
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

/// Removes the link `name` of [`ROOTS`], so nix's collector may delete what it held.
///
/// # Errors
///
/// Returns the error of removing it; none where it is absent.
pub async fn unroot(name: &str) -> Result<()> {
    let Some(roots) = opened().await? else {
        return Ok(());
    };
    match roots.unlink_file_at(name.to_owned()).await {
        Ok(()) | Err(ErrorCode::NoEntry) => Ok(()),
        Err(code) => Err(failed(&format!("remove `{ROOTS}/{name}`"), code).into()),
    }
}

/// Brings the links of [`ROOTS`] named `<prefix>-<hash part>` to `stated`: roots each stated path
/// not yet rooted, and removes each link of `prefix` no stated path names.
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

/// Opens [`ROOTS`]; `None` where it is absent.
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

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    const A: &str = "/nix/store/rgvx8qcw68vk0jy581zc2ij45vd3ihbd-a";
    const B: &str = "/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-b";

    // Each operation names its paths after nix-store's operation, its log as JSON.
    #[test]
    fn each_operation_names_its_paths_after_its_flags() {
        let paths = [StorePath(A.into()), StorePath(B.into())];
        let command = on(&["--check-validity", "--print-invalid"], &paths);
        assert_eq!(command.program, NIX_STORE);
        expect![[r#"
            [
                "--log-format",
                "internal-json",
                "--check-validity",
                "--print-invalid",
                "/nix/store/rgvx8qcw68vk0jy581zc2ij45vd3ihbd-a",
                "/nix/store/jwq8navmnqrj8mpiy15cyrswz6h0v854-b",
            ]
        "#]]
        .assert_debug_eq(&command.arguments);
    }

    // What nix-store prints is a store path per line; any other line is refused.
    #[test]
    fn printed_paths_are_one_per_line() {
        let printed = format!("{A}\n{B}\n");
        assert_eq!(
            paths(printed.as_bytes()).expect("two paths"),
            [StorePath(A.into()), StorePath(B.into())]
        );
        assert_eq!(paths(b"").expect("none"), []);
        assert!(matches!(
            paths(b"warning: something\n"),
            Err(Error::Invalid { .. })
        ));
    }
}
