//! `deploy`: evaluates the locket's flake and its apps' flakes through nix, and publishes what they
//! need built.
//!
//! It exports `locket:deploy/deploy`. Its setting [`DIRECTORY`], which the `locket` command gives,
//! names the locket's directory, which its grant reads: a standard flake, whose outputs
//! `nixosConfigurations` and `darwinConfigurations` hold each host's configuration. Its setting
//! [`PORT`] is the port of the cache it publishes to.
//!
//! `evaluate` has nix print, of each configuration asked for, its system's derivation, its
//! platform and what its modules ask of locket ([`evaluation::configurations`]). Of each app, it
//! locks the app's flake to the revision its address names now ([`evaluation::metadata`]), reads
//! the locked source's world ([`world`]) and `component.toml` from the store, and has nix
//! evaluate its component's derivation on the platform asked for
//! ([`evaluation::derivation`]). Nothing it reads is outside the locket's directory and the
//! store.
//!
//! `build` copies the closure of each derivation not yet published to the cache in one `nix copy`,
//! then publishes each on `locket:derivation@1`, conditional on its path holding no event. A
//! builder substitutes the derivation and every derivation it needs from the cache, and realises
//! what the cache lacks, so derivations are published in no order among themselves, each after
//! its closure is in the cache.

mod error;
pub mod evaluation;
pub mod world;

use std::collections::BTreeMap;

use bindings::exports::locket::deploy::deploy as wit;
use locket::component::types;
use locket::filesystem::{directory, failed};
use locket::schema::declaration::Platform;
use locket::schema::deploy::{App, Derivation, Evaluated, Host, Source};
use locket::schema::nix;
use locket::schema::setting::DIRECTORY;
use locket::{Topic, setting};
use nix_store::cache::PORT;
use nix_store::{Cache, proc};
use wasip3::filesystem::types::{
    Descriptor, DescriptorFlags, DescriptorType, ErrorCode, OpenFlags, PathFlags,
};

pub use error::Error;

use crate::evaluation::{OUTPUTS, STORE};
use crate::world::{DEPS, Files};

/// The file of an app's flake that states what it requires.
const COMPONENT: &str = "component.toml";

/// The component: it exports `locket:deploy/deploy`.
struct Deploy;

impl wit::Guest for Deploy {
    async fn evaluate(
        hosts: Vec<String>,
        apps: Vec<(String, Source)>,
    ) -> Result<Evaluated, types::Error> {
        Ok(evaluate(hosts, apps)
            .await
            .map_err(locket::schema::Error::from)?)
    }

    async fn build(derivations: Vec<Derivation>) -> Result<(), types::Error> {
        let derivations = derivations.into_iter().map(nix::Derivation::try_from);
        let derivations = derivations.collect::<locket::schema::Result<Vec<_>>>()?;
        Ok(build(derivations)
            .await
            .map_err(locket::schema::Error::from)?)
    }
}

/// Evaluates the configurations `names` of the locket's flake, and the apps `apps`.
async fn evaluate(names: Vec<String>, apps: Vec<(String, Source)>) -> Result<Evaluated, Error> {
    let granted: String = setting(DIRECTORY)?;
    let mut hosts: BTreeMap<String, Host> = BTreeMap::new();
    for output in OUTPUTS {
        let command = proc::nix(evaluation::configurations(&granted, output, &names));
        hosts.extend(evaluation::hosts(&proc::output(command).await?)?);
    }
    let mut evaluated = Evaluated {
        hosts: Vec::with_capacity(names.len()),
        apps: Vec::with_capacity(apps.len()),
    };
    for name in names {
        let host = hosts
            .remove(&name)
            .ok_or_else(|| Error::Unconfigured(name.clone()))?;
        evaluated.hosts.push((name, host));
    }
    let store = directory(STORE)?;
    for (name, source) in apps {
        let app = app(&store, &name, &source).await?;
        evaluated.apps.push((name, app));
    }
    Ok(evaluated)
}

/// Returns the app `name`, its flake at `source.address` locked to the revision it names now and
/// evaluated on `source.platform`.
async fn app(store: &Descriptor, name: &str, source: &Source) -> Result<App, Error> {
    let metadata = proc::output(proc::nix(evaluation::metadata(&source.address))).await?;
    let locked = evaluation::locked(&metadata)?;
    let platform = Platform::from(source.platform);
    let command = proc::nix(evaluation::derivation(&locked.url, platform));
    let path = proc::output(command).await?;
    let path = String::from_utf8(path).map_err(|error| Error::Invalid {
        what: "derivation",
        value: String::from_utf8_lossy(error.as_bytes()).into_owned(),
    })?;
    let placed = proc::output(proc::nix(evaluation::prefetch(&locked.url))).await?;
    let placed = evaluation::source(&placed)?.store_path;
    let relative = evaluation::relative(&placed)?;
    let directory = open(store, relative)
        .await?
        .ok_or_else(|| Error::Missing(placed.clone()))?;
    let world = world::world(&wit_files(&directory).await?).map_err(|message| Error::World {
        component: name.to_owned(),
        message,
    })?;
    let requirements = read(&directory, COMPONENT).await?;
    let requirements = requirements
        .map(|bytes| text(Some(bytes), || format!("{placed}/{COMPONENT}")))
        .transpose()?;
    Ok(App {
        locked: locked.url,
        derivation: Derivation {
            path: path.trim().to_owned(),
            platform: source.platform,
        },
        imports: world.imports,
        exports: world.exports,
        requirements,
    })
}

/// Returns the error of reading `path`, which failed with `code`.
fn unread(path: &str, code: ErrorCode) -> Error {
    failed(&format!("read `{path}`"), code).into()
}

/// Opens the directory `path` of `directory`, each link followed; `None` where there is none.
async fn open(directory: &Descriptor, path: &str) -> Result<Option<Descriptor>, Error> {
    let opened = directory
        .open_at(
            PathFlags::SYMLINK_FOLLOW,
            path.to_owned(),
            OpenFlags::DIRECTORY,
            DescriptorFlags::READ,
        )
        .await;
    match opened {
        Ok(opened) => Ok(Some(opened)),
        Err(ErrorCode::NoEntry) => Ok(None),
        Err(code) => Err(unread(path, code)),
    }
}

/// Returns the bytes of the file `path` of `directory`, each link followed; `None` where there is
/// none.
async fn read(directory: &Descriptor, path: &str) -> Result<Option<Vec<u8>>, Error> {
    let opened = directory
        .open_at(
            PathFlags::SYMLINK_FOLLOW,
            path.to_owned(),
            OpenFlags::empty(),
            DescriptorFlags::READ,
        )
        .await;
    let file = match opened {
        Ok(file) => file,
        Err(ErrorCode::NoEntry) => return Ok(None),
        Err(code) => return Err(unread(path, code)),
    };
    let (content, end) = file.read_via_stream(0);
    let bytes = content.collect().await;
    end.await.map_err(|code| unread(path, code))?;
    Ok(Some(bytes))
}

/// Returns `bytes`, the file `path` names, as text.
///
/// # Errors
///
/// Returns [`Error::Missing`] where there is no file, and [`Error::Invalid`] where it is not
/// UTF-8.
fn text(bytes: Option<Vec<u8>>, path: impl FnOnce() -> String) -> Result<String, Error> {
    let bytes = bytes.ok_or_else(|| Error::Missing(path()))?;
    String::from_utf8(bytes).map_err(|error| Error::Invalid {
        what: "text",
        value: String::from_utf8_lossy(error.as_bytes()).into_owned(),
    })
}

/// Returns each entry of `directory` by its name, and its type with each link followed.
async fn entries(directory: &Descriptor) -> Result<Vec<(String, DescriptorType)>, Error> {
    let (listed, end) = directory.read_directory();
    let listed = listed.collect().await;
    end.await.map_err(|code| unread(".", code))?;
    let mut entries = Vec::with_capacity(listed.len());
    for entry in listed {
        let stat = directory
            .stat_at(PathFlags::SYMLINK_FOLLOW, entry.name.clone())
            .await;
        let stat = stat.map_err(|code| unread(&entry.name, code))?;
        entries.push((entry.name, stat.type_));
    }
    Ok(entries)
}

/// Returns the WIT files of the package `directory` holds: its own `*.wit`, each `deps/*.wit`,
/// and each `*.wit` of each directory of `deps/`.
async fn wit_files(directory: &Descriptor) -> Result<Files, Error> {
    let mut files = Files::new();
    let is_wit = |name: &str, kind: &DescriptorType| {
        matches!(kind, DescriptorType::RegularFile) && name.ends_with(".wit")
    };
    for (name, kind) in entries(directory).await? {
        if is_wit(&name, &kind) {
            let bytes = read(directory, &name).await?;
            files.insert(name.clone(), text(bytes, || name.clone())?);
        }
    }
    let Some(deps) = open(directory, DEPS).await? else {
        return Ok(files);
    };
    for (name, kind) in entries(&deps).await? {
        let path = format!("{DEPS}/{name}");
        if is_wit(&name, &kind) {
            let bytes = read(&deps, &name).await?;
            files.insert(path.clone(), text(bytes, || path)?);
        } else if matches!(kind, DescriptorType::Directory) {
            let package = open(&deps, &name)
                .await?
                .ok_or_else(|| Error::Missing(path.clone()))?;
            for (file, kind) in entries(&package).await? {
                if is_wit(&file, &kind) {
                    let path = format!("{path}/{file}");
                    let bytes = read(&package, &file).await?;
                    files.insert(path.clone(), text(bytes, || path)?);
                }
            }
        }
    }
    Ok(files)
}

/// Copies the closure of each of `derivations` not yet published to the host's cache, then
/// publishes each on `locket:derivation@1` where its path holds no event.
async fn build(derivations: Vec<nix::Derivation>) -> Result<(), Error> {
    let cache: Cache = setting(PORT)?;
    let topic = Topic::<nix::Derivation>::open().await?;
    let mut unpublished = Vec::new();
    for derivation in derivations {
        let cas = topic.cas(&derivation.path).await?;
        if cas.current().is_none() {
            unpublished.push((derivation, cas));
        }
    }
    if unpublished.is_empty() {
        return Ok(());
    }
    let paths = unpublished.iter().map(|(derivation, _)| &derivation.path);
    proc::output(proc::nix(cache.publish(paths))).await?;
    for (derivation, cas) in unpublished {
        // A swap that fails finds the path published since it was read.
        let _published = topic.swap(cas, &derivation).await?;
    }
    Ok(())
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Deploy`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Deploy;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:deploy-component/deploy",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:machine/types@1.0.0": ::locket::schema::provider::machine,
            "locket:dns/types@1.0.0": ::locket::schema::provider::dns,
            "locket:deploy/types@1.0.0": ::locket::schema::deploy,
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

    export!(Deploy with_types_in self);
}
