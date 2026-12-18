//! `nix`: builds the store paths that the declaration assigns to this builder's platforms, and
//! serves its store as a nix binary cache.
//!
//! Its `wasi:cli/run` follows its kernel's declarations ([`system::reconcile`]). For each
//! declaration that becomes the newest, it goes through the store paths this builder builds
//! ([`system::builds`]) that are missing from its store, one at a time, and acts on each as
//! `build::next` decides from the path's newest build on `locket.build.v3`. A failed build of the
//! declaration's serial is left as it is. A build in progress is resumed. Any other build is
//! started, including one that ended `Ok`, because the store no longer has its output (as happens
//! when a builder is recreated). Each build it publishes is conditional on the one it read. It
//! realises the derivation with nix's own substituters (`build::arguments`), roots the output,
//! and publishes the result of the build: done, or the reason it failed. It then updates the links
//! it owns in [`ROOTS`](system::store::ROOTS) to match what it builds, so that nix's garbage
//! collector can delete paths that no declaration needs.
//!
//! It exports `locket:nix/cache` over the host's store. The narinfo of a path the store holds is
//! the store's registration of it ([`store::registrations`]), its NAR uncompressed, signed by the
//! key the component derives through `locket:kernel/identity` for `nix-cache`, under the name the
//! newest declaration ([`locket::declaration`]) gives the builder's key; its NAR is
//! `nix-store --dump`'s. A request for a path missing from the store is answered as
//! `build::answer` decides under the newest declaration: no narinfo for a path the builder does
//! not build; `retry` while the path is being built, if no declaration has been received, or if
//! the requester's declaration is newer; and `reject` once its build has failed. It also exports
//! `locket:nix/copy`, which no component imports, so only the operator can add to the store: it
//! writes what the operator sends to a [`Cache`] and adds it with `nix copy`.

mod build;

use std::sync::Arc;

use bindings::exports::locket::nix::cache::{self as served, Contents};
use bindings::exports::locket::nix::copy;
use bindings::exports::wasi::cli::run;
use locket::Declared;
use locket::identity::{self, Purpose};
use locket::schema::database::Expected;
use locket::schema::declaration::Built;
use locket::schema::nix::narinfo::NarInfo;
use locket::schema::nix::{Build, BuildStage, StorePath};
use locket::schema::{Name, Report, Transient as _};
use locket::types::Error;
use locket::{Topic, setting};
use system::cache::{Cache, Trust};
use system::log::{nix, output};
use system::{Result, store};
use zeroize::Zeroizing;

use crate::build::{Act, BUILT, Refusal};

/// The name of the [`Cache`] that the operator's objects are written to.
const ADDED: &str = "add";

/// The component: it exports `wasi:cli/run`, `locket:nix/cache` and `locket:nix/copy`.
struct Nix;

impl run::Guest for Nix {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = system::reconcile("making what the declaration states", round).await;
        eprintln!("nix stopped: {}", Report::new(&error));
        Err(())
    }
}

/// Builds each store path that `declared` assigns to this builder ([`system::builds`]) and that
/// is missing from its store, and roots the outputs.
async fn round(declared: Arc<Declared>) -> Result<()> {
    let host: Name = setting(locket::schema::setting::HOST)?;
    let made = system::builds(&declared, &host);
    let paths: Vec<StorePath> = made.iter().map(|built| built.path.clone()).collect();
    let lacking = store::missing(&paths).await?;
    for built in made.iter().filter(|built| lacking.contains(&built.path)) {
        make(declared.envelope.serial, built).await?;
    }
    let held = store::missing(&paths).await?;
    let kept: Vec<StorePath> = paths
        .into_iter()
        .filter(|path| !held.contains(path))
        .collect();
    store::keep(BUILT, &kept).await
}

/// Builds `built`, which is missing from the store, for the declaration of `serial` as
/// [`build::next`] decides from its newest build, and publishes the result. Each build is published conditional on the
/// newest one read or published.
///
/// # Errors
///
/// Returns [`system::Error::Uncopied`] where the derivation to build is not in the store yet, and
/// the errors of the database and of nix.
async fn make(serial: u64, built: &Built) -> Result<()> {
    let builds = Topic::<Build>::new();
    let derivation = &built.derivation.path;
    let read = builds.get(derivation).await?;
    let expected = Expected::of(read.as_ref().map(|event| event.offset));
    let last = read.as_ref().and_then(|event| event.value.as_ref());
    let publish = |stage| Build {
        derivation: derivation.clone(),
        serial,
        stage,
    };
    let act = build::next(serial, Some(built), last);
    if matches!(act, Act::Begin | Act::Resume)
        && !store::missing(std::slice::from_ref(derivation))
            .await?
            .is_empty()
    {
        return Err(system::Error::Uncopied(derivation.clone()));
    }
    let expected = match act {
        Act::Unmade | Act::Failed(_) => return Ok(()),
        Act::Resume => expected,
        Act::Begin => {
            match builds
                .update(&publish(BuildStage::Building), expected)
                .await?
            {
                Ok(offset) => Expected::Newest(offset),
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
    async fn narinfo(serial: u64, path: String) -> std::result::Result<Option<String>, Error> {
        let path: StorePath = path.parse()?;
        let lacking = store::missing(std::slice::from_ref(&path))
            .await
            .map_err(answered)?;
        if !lacking.is_empty() {
            refused(serial, &path).await?;
            return Ok(None);
        }
        let host: Name = setting(locket::schema::setting::HOST)?;
        let declaration = locket::declaration().ok_or(Refusal::Undeclared)?;
        let builder = (declaration.builders.iter()).find(|builder| builder.host == host);
        let builder = builder.ok_or(Refusal::Unbuilding {
            held: declaration.serial,
            serial,
        })?;
        let registered = store::registrations(std::slice::from_ref(&path)).await;
        let mut narinfo = registered
            .map_err(answered)?
            .into_iter()
            .find(|narinfo| narinfo.path == path)
            .ok_or(Refusal::Absent { path })?;
        let secret = Zeroizing::new(identity::derive(Purpose::NixCache).await?);
        let secret: &[u8; 32] = secret.as_slice().try_into().map_err(|_| Refusal::Keyless)?;
        narinfo.sign(&builder.key.name, secret);
        Ok(Some(narinfo.to_string()))
    }

    async fn nar(path: String) -> std::result::Result<Contents, Error> {
        let path: StorePath = path.parse()?;
        let lacking = store::missing(std::slice::from_ref(&path))
            .await
            .map_err(answered)?;
        if !lacking.is_empty() {
            return Err(Refusal::Absent { path }.into());
        }
        let (content, child) = store::dump(&path).await.map_err(answered)?;
        let (end, ended) = bindings::wit_future::new::<std::result::Result<(), Error>>(cut);
        wit_bindgen::spawn_local(async move {
            drop(end.write(child.wait().await.map_err(answered)).await);
        });
        Ok((content, ended))
    }
}

impl copy::Guest for Nix {
    async fn missing(paths: Vec<String>) -> std::result::Result<Vec<String>, Error> {
        let missing = store::missing(&parsed(&paths)?).await.map_err(answered)?;
        Ok(missing.into_iter().map(String::from).collect())
    }

    async fn add(narinfos: Vec<String>, nars: Contents) -> std::result::Result<(), Error> {
        let (mut nars, end) = nars;
        let narinfos = (narinfos.iter())
            .map(|narinfo| narinfo.parse::<NarInfo>())
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let paths: Vec<StorePath> = narinfos
            .iter()
            .map(|narinfo| narinfo.path.clone())
            .collect();
        let lacking = store::missing(&paths).await.map_err(answered)?;
        let cache = Cache::create(ADDED).await.map_err(answered)?;
        for narinfo in &narinfos {
            cache.take(narinfo, &mut nars).await.map_err(answered)?;
        }
        let rest = nars.collect().await;
        end.await?;
        if !rest.is_empty() {
            return Err(answered(system::Error::Invalid {
                what: "NARs",
                value: format!("{} bytes after the last NAR", rest.len()),
            }));
        }
        if !lacking.is_empty() {
            cache
                .copy(&lacking, Trust::Operator)
                .await
                .map_err(answered)?;
        }
        cache.remove().await.map_err(answered)
    }
}

/// Returns the refusal of a request for `path`, missing from the store, made under the
/// declaration of `serial`, as [`build::answer`] decides under the newest declaration; or
/// nothing, where the builder does not build `path` and so has no narinfo of it.
async fn refused(serial: u64, path: &StorePath) -> std::result::Result<(), Error> {
    let host: Name = setting(locket::schema::setting::HOST)?;
    let declared = locket::declared().ok_or(Refusal::Undeclared)?;
    let made = system::builds(&declared, &host);
    let built = made.iter().find(|built| built.path == *path);
    let last = match built {
        Some(built) => Topic::<Build>::new().get(&built.derivation.path).await?,
        None => None,
    };
    let last = last.and_then(|event| event.value);
    let held = declared.envelope.serial;
    let act = build::next(held, built, last.as_ref());
    Ok(build::answer(held, serial, &act, path)?)
}

/// Converts `error` into the error a request returns.
fn answered(error: system::Error) -> Error {
    Error::from(error)
}

/// Returns the result of a NAR whose program ended without writing its result.
fn cut() -> std::result::Result<(), Error> {
    Err(Refusal::Cut.into())
}

/// Returns `paths` as store paths.
fn parsed(paths: &[String]) -> std::result::Result<Vec<StorePath>, Error> {
    let parsed = paths.iter().map(|path| path.parse::<StorePath>());
    Ok(parsed.collect::<std::result::Result<_, _>>()?)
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
            "locket:database/database@2.0.0": ::locket::database,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:kernel/proc@3.0.0": ::locket::proc,
            "locket:kernel/identity@3.0.0": ::locket::identity,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Nix with_types_in self);
}
