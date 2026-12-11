//! `nix`: makes what the declaration states of its builder's platforms, and serves its store.
//!
//! Told each declaration of `locket:declaration@2`, it takes each store path the builder makes
//! ([`Declaration::builds`]) that its store lacks, in turn, as [`due`] states of the path's
//! build on `locket:build@2`: a build of the declaration's serial that failed stands, one that
//! ended `Ok` is begun again, since the store lacks what it made, as a builder made again does;
//! and any other is begun or resumed. It realises the derivation with nix's own substituters
//! ([`build::arguments`]), roots the output, and publishes the build's end: done, or why it
//! failed. Then the links of [`ROOTS`](nix_store::store::ROOTS) it owns are brought to what it
//! makes, so nix's collector may delete what no declaration needs.
//!
//! It exports `locket:nix/store` over its host's store: a path its store lacks is answered as
//! [`build::unserved`] states, `retry` while it is being built and `reject` once its build
//! failed.

pub mod build;

use bindings::exports::locket::keyvalue::watcher;
use bindings::exports::locket::nix::store::{self as served, Exported};
use locket::component::types::Error;
use locket::keyvalue::store::Bucket;
use locket::schema::declaration::{Built, Declaration};
use locket::schema::nix::{Build, BuildStage, Due, StorePath, due};
use locket::schema::{Name, Report};
use locket::{Topic, open, retry, setting};
use nix_store::proc::{self, output};
use nix_store::{Result, store};

use crate::build::BUILT;

/// The component: it exports `locket:keyvalue/watcher` and `locket:nix/store`.
struct Nix;

impl watcher::Guest for Nix {
    async fn on_set(_: Bucket, _: String, value: Vec<u8>) {
        if let Err(error) = retry(
            "making what the declaration states",
            nix_store::Error::is_transient,
            || told(&value),
        )
        .await
        {
            eprintln!("not made: {}", Report::new(&error));
        }
    }

    async fn on_delete(_: Bucket, _: String) {}
}

/// Makes each store path the declaration `value` encodes states of this builder, where the
/// locket's key signed it, and roots what it makes.
async fn told(value: &[u8]) -> Result<()> {
    let host: Name = setting(locket::schema::setting::HOST)?;
    let declaration = open(&locket::schema::decode(value)?)?;
    let builds = Topic::<Build>::open().await?;
    let made: Vec<&Built> = declaration.builds(&host).collect();
    let paths: Vec<StorePath> = made.iter().map(|built| built.path.clone()).collect();
    let lacking = store::missing(&paths).await?;
    for built in made
        .into_iter()
        .filter(|built| lacking.contains(&built.path))
    {
        make(&declaration, &builds, built).await?;
    }
    let held = store::missing(&paths).await?;
    let kept: Vec<StorePath> = paths
        .into_iter()
        .filter(|path| !held.contains(path))
        .collect();
    store::keep(BUILT, &kept).await
}

/// Makes `built`, which the store lacks, for `declaration` where its build of the declaration's
/// serial is due or ended `Ok`, and publishes the build's end.
async fn make(declaration: &Declaration, builds: &Topic<Build>, built: &Built) -> Result<()> {
    let derivation = &built.derivation.path;
    let cas = builds.cas(derivation).await?;
    let publish = |stage| Build {
        derivation: derivation.clone(),
        serial: declaration.serial,
        stage,
    };
    let attempt = cas.current().map(Build::attempt);
    let made = cas
        .current()
        .is_some_and(|build| build.stage == BuildStage::Done(Ok(())));
    let cas = match due(declaration.serial, attempt) {
        Due::Done if !made => return Ok(()),
        Due::Resume => cas,
        Due::Done | Due::Begin => match builds.swap(cas, &publish(BuildStage::Building)).await? {
            Ok(()) => builds.cas(derivation).await?,
            Err(_) => return Ok(()),
        },
    };
    let outcome = match realise(built).await {
        Err(error) if error.is_transient() => return Err(error),
        Err(error) => Err(error.into()),
        Ok(()) => Ok(()),
    };
    if builds
        .swap(cas, &publish(BuildStage::Done(outcome)))
        .await?
        .is_err()
    {
        eprintln!("the build of `{derivation}` was published by another round");
    }
    Ok(())
}

/// Realises `built`'s derivation and roots its path.
async fn realise(built: &Built) -> Result<()> {
    output(proc::nix(build::arguments(&built.derivation))).await?;
    store::root(&format!("{BUILT}-{}", built.path.hash_part()), &built.path).await
}

impl served::Guest for Nix {
    async fn requisites(paths: Vec<String>) -> std::result::Result<Vec<String>, Error> {
        let paths = parsed(paths)?;
        serves(&paths).await?;
        let closure = store::requisites(&paths).await.map_err(answered)?;
        Ok(strings(closure))
    }

    async fn missing(paths: Vec<String>) -> std::result::Result<Vec<String>, Error> {
        let missing = store::missing(&parsed(paths)?).await.map_err(answered)?;
        Ok(strings(missing))
    }

    async fn export(paths: Vec<String>) -> std::result::Result<Exported, Error> {
        let paths = parsed(paths)?;
        serves(&paths).await?;
        let (content, child) = store::export(&paths).await.map_err(answered)?;
        let (end, ended) = bindings::wit_future::new::<std::result::Result<(), Error>>(cut);
        wit_bindgen::spawn_local(async move {
            drop(end.write(child.wait().await.map_err(answered)).await);
        });
        Ok((content, ended))
    }

    async fn import(content: Exported) -> std::result::Result<(), Error> {
        let (content, end) = content;
        let imported = store::import(content).await;
        end.await?;
        imported.map_err(answered)
    }
}

/// Returns why this builder does not serve `paths` now, where its store lacks one.
async fn serves(paths: &[StorePath]) -> std::result::Result<(), Error> {
    let lacking = store::missing(paths).await.map_err(answered)?;
    let Some(path) = lacking.first() else {
        return Ok(());
    };
    let host: Name = setting(locket::schema::setting::HOST)?;
    let declaration = locket::declaration().await?;
    let declaration = declaration
        .ok_or_else(|| locket::schema::Error::Retry("no declaration is published".into()))?;
    let build = match build::making(&declaration, &host, path) {
        Some(built) => {
            Topic::<Build>::open()
                .await?
                .get(&built.derivation.path)
                .await?
        }
        None => None,
    };
    Err(build::unserved(&declaration, &host, path, build.as_ref()).into())
}

/// Returns `error` as a request answers it.
fn answered(error: nix_store::Error) -> Error {
    locket::schema::Error::from(error).into()
}

/// Returns the end of an export whose program's end was not written.
fn cut() -> std::result::Result<(), Error> {
    Err(locket::schema::Error::Retry("the export ended unfinished".into()).into())
}

/// Returns `paths` as store paths.
fn parsed(paths: Vec<String>) -> std::result::Result<Vec<StorePath>, Error> {
    let parsed: locket::schema::Result<Vec<StorePath>> =
        paths.iter().map(|path| path.parse()).collect();
    parsed.map_err(Error::from)
}

/// Returns `paths` as `locket:nix/store` carries them.
fn strings(paths: Vec<StorePath>) -> Vec<String> {
    paths.into_iter().map(|path| path.0).collect()
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Nix`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Nix;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:nix-component/nix",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:keyvalue/store@0.1.0": ::locket::keyvalue::store,
            "locket:keyvalue/atomics@0.1.0": ::locket::keyvalue::atomics,
            "locket:proc/proc@1.0.0": ::locket::proc::proc,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Nix with_types_in self);
}
