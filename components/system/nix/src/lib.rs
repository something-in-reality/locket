//! `nix`: builds the store paths that the declaration assigns to this builder's platforms, and
//! serves its store.
//!
//! Its `wasi:cli/run` subscribes to `locket:declaration@6` ([`system::reconcile`]). For each
//! declaration that becomes the newest, it goes through the store paths this builder builds
//! ([`Declaration::builds`]) that are missing from its store, one at a time, and acts on each as
//! `build::next` decides from the path's newest build on `locket:build@2`. A failed build of the
//! declaration's serial is left as it is. A build in progress is resumed. Any other build is
//! started, including one that ended `Ok`, because the store no longer has its output (as happens
//! when a builder is recreated). Each build it publishes is conditional on the one it read. It
//! realises the derivation with nix's own substituters (`build::arguments`), roots the output,
//! and publishes the result of the build: done, or the reason it failed. It then updates the links
//! it owns in [`ROOTS`](system::store::ROOTS) to match what it builds, so that nix's garbage
//! collector can delete paths that no declaration needs.
//!
//! It exports `locket:nix/store` over the host's store. A request for a path missing from the
//! store is answered as `build::answer` decides under the newest declaration
//! ([`locket::declaration`]): `retry` while the path is being built, if no declaration has been
//! received, or if the requester's declaration is newer; and `reject` once its build has failed. It also exports `locket:nix/copy`, which no
//! component imports, so only the operator can add to the store.

mod build;

use std::sync::Arc;

use bindings::exports::locket::nix::copy;
use bindings::exports::locket::nix::store::{self as served, Exported};
use bindings::exports::wasi::cli::run;
use locket::schema::database::Offset;
use locket::schema::declaration::{Built, Declaration};
use locket::schema::nix::{Build, BuildStage, StorePath};
use locket::schema::{Name, Report, Transient as _};
use locket::types::Error;
use locket::{Topic, setting};
use system::log::{nix, output};
use system::{Result, store};

use crate::build::{Act, BUILT};

/// The component: it exports `wasi:cli/run`, `locket:nix/store` and `locket:nix/copy`.
struct Nix;

impl run::Guest for Nix {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = system::reconcile("making what the declaration states", round).await;
        eprintln!("nix stopped: {}", Report::new(&error));
        Err(())
    }
}

/// Builds each store path that `declaration` assigns to this builder and that is missing from
/// its store, and roots the outputs.
async fn round(declaration: Arc<Declaration>) -> Result<()> {
    let host: Name = setting(locket::schema::setting::HOST)?;
    let made: Vec<&Built> = declaration.builds(&host).collect();
    let paths: Vec<StorePath> = made.iter().map(|built| built.path.clone()).collect();
    let lacking = store::missing(&paths).await?;
    for built in made
        .into_iter()
        .filter(|built| lacking.contains(&built.path))
    {
        make(&declaration, built).await?;
    }
    let held = store::missing(&paths).await?;
    let kept: Vec<StorePath> = paths
        .into_iter()
        .filter(|path| !held.contains(path))
        .collect();
    store::keep(BUILT, &kept).await
}

/// Builds `built`, which is missing from the store, for `declaration` as [`build::next`] decides
/// from its newest build, and publishes the result. Each build is published conditional on the
/// newest one read or published.
async fn make(declaration: &Declaration, built: &Built) -> Result<()> {
    let builds = Topic::<Build>::new();
    let derivation = &built.derivation.path;
    let read = builds.get(derivation).await?;
    let expected = read.as_ref().map_or(Offset::ZERO, |event| event.offset);
    let last = read.as_ref().and_then(|event| event.value.as_ref());
    let publish = |stage| Build {
        derivation: derivation.clone(),
        serial: declaration.serial,
        stage,
    };
    let expected = match build::next(declaration, Some(built), last) {
        Act::Unmade | Act::Failed(_) => return Ok(()),
        Act::Resume => expected,
        Act::Begin => {
            match builds
                .update(&publish(BuildStage::Building), expected)
                .await?
            {
                Ok(offset) => offset,
                Err(_) => return Ok(()),
            }
        }
    };
    let outcome = match realise(built).await {
        Err(error) if error.is_transient() => return Err(error),
        Err(error) => Err(error.into()),
        Ok(()) => Ok(()),
    };
    if builds
        .update(&publish(BuildStage::Done(outcome)), expected)
        .await?
        .is_err()
    {
        eprintln!("the build of `{derivation}` was published by another round");
    }
    Ok(())
}

/// Realises `built`'s derivation and roots its path.
async fn realise(built: &Built) -> Result<()> {
    output(nix(build::arguments(&built.derivation))).await?;
    store::root(&format!("{BUILT}-{}", built.path.hash_part()), &built.path).await
}

impl served::Guest for Nix {
    async fn requisites(
        serial: u64,
        paths: Vec<String>,
    ) -> std::result::Result<Vec<String>, Error> {
        let paths = parsed(paths)?;
        serves(serial, &paths).await?;
        let closure = store::requisites(&paths).await.map_err(answered)?;
        Ok(strings(closure))
    }

    async fn missing(paths: Vec<String>) -> std::result::Result<Vec<String>, Error> {
        let missing = store::missing(&parsed(paths)?).await.map_err(answered)?;
        Ok(strings(missing))
    }

    async fn export(serial: u64, paths: Vec<String>) -> std::result::Result<Exported, Error> {
        let paths = parsed(paths)?;
        serves(serial, &paths).await?;
        let (content, child) = store::export(&paths).await.map_err(answered)?;
        let (end, ended) = bindings::wit_future::new::<std::result::Result<(), Error>>(cut);
        wit_bindgen::spawn_local(async move {
            drop(end.write(child.wait().await.map_err(answered)).await);
        });
        Ok((content, ended))
    }
}

impl copy::Guest for Nix {
    async fn import(content: Exported) -> std::result::Result<(), Error> {
        let (content, end) = content;
        let imported = store::import(content).await;
        end.await?;
        imported.map_err(answered)
    }
}

/// Returns an error explaining why this builder cannot serve `paths` to a requester under the
/// declaration of `serial` now, if one of them is missing from its store, as [`build::answer`]
/// decides under the newest declaration.
async fn serves(serial: u64, paths: &[StorePath]) -> std::result::Result<(), Error> {
    let lacking = store::missing(paths).await.map_err(answered)?;
    let Some(path) = lacking.first() else {
        return Ok(());
    };
    let host: Name = setting(locket::schema::setting::HOST)?;
    let declaration = locket::declaration()
        .ok_or_else(|| locket::schema::Error::Retry("no declaration".into()))?;
    let built = build::making(&declaration, &host, path);
    let last = match built {
        Some(built) => Topic::<Build>::new().get(&built.derivation.path).await?,
        None => None,
    };
    let last = last.and_then(|event| event.value);
    let act = build::next(&declaration, built, last.as_ref());
    Err(build::answer(&declaration, serial, &act, path).into())
}

/// Converts `error` into the error a request returns.
fn answered(error: system::Error) -> Error {
    locket::schema::Error::from(error).into()
}

/// Returns the result of an export whose program ended without writing its result.
fn cut() -> std::result::Result<(), Error> {
    Err(locket::schema::Error::Retry("export ended early".into()).into())
}

/// Returns `paths` as store paths.
fn parsed(paths: Vec<String>) -> std::result::Result<Vec<StorePath>, Error> {
    let parsed = paths.iter().map(|path| path.parse::<StorePath>());
    let parsed: locket::schema::Result<Vec<StorePath>> = parsed.map(|path| Ok(path?)).collect();
    parsed.map_err(Error::from)
}

/// Returns `paths` as strings, the form `locket:nix/store` uses.
fn strings(paths: Vec<StorePath>) -> Vec<String> {
    paths.into_iter().map(|path| path.0).collect()
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Nix`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Nix;

    wit_bindgen::generate!({
        path: ["../../../crates/locket/wit", "world.wit"],
        world: "locket:nix-component/nix",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:database/database@1.0.0": ::locket::database,
            "locket:kernel/proc@3.0.0": ::locket::proc,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Nix with_types_in self);
}
