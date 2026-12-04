//! The engine every app of the runner shares, its linker, and an app's component loaded against
//! its grants.
//!
//! A component is refused that imports an interface the runner does not implement
//! ([`Error::Unimplemented`]) or that its options do not grant ([`Error::Ungranted`]), or that
//! lacks `wasi:http/handler` while it has an ingress or `wasi:keyvalue/watcher` while it watches a
//! bucket ([`Error::Unexported`]).

use client::identity::Name;
use wasmtime::component::{Component, Linker};
use wasmtime::{Config as EngineConfig, Engine as Wasmtime};
use wasmtime_wasi_http::WasiHttp;
use wasmtime_wasi_http::p3::bindings::ServicePre;
use wasmtime_wasi_http::p3::bindings::http::{client as http_client, types as http_types};

use crate::EPOCH;
use crate::blobstore;
use crate::config::{App, Config, Outgoing};
use crate::error::{Error, Result};
use crate::keyvalue::{self, WatchServicePre};
use crate::state::State;

/// The interfaces the runner implements for every app, as the start of an import's name.
const IMPLEMENTED: [&str; 10] = [
    "wasi:cli/",
    "wasi:clocks/",
    "wasi:random/",
    "wasi:http/types@",
    "wasi:keyvalue/store@",
    "wasi:keyvalue/atomics@",
    "wasi:keyvalue/batch@",
    "wasi:config/store@",
    "wasi:blobstore/",
    "wasi:io/",
];

/// The interfaces the runner implements for an app its options grant, as the start of an
/// import's name.
const GRANTED: [(&str, Outgoing); 2] = [
    ("wasi:http/client@", Outgoing::Http),
    ("wasi:sockets/", Outgoing::Sockets),
];

/// The export an app with an ingress has.
const HANDLER: &str = "wasi:http/handler";

/// The export an app that watches a bucket has.
const WATCHER: &str = "wasi:keyvalue/watcher";

/// Loads every app of `config` against its grants, as the runner loads them, without joining the
/// locket or reading a secret.
///
/// # Errors
///
/// The errors of loading an app: [`Error::Engine`], [`Error::Compile`],
/// [`Error::Unimplemented`], [`Error::Ungranted`], [`Error::Link`] and [`Error::Unexported`].
pub fn check(config: &Config) -> Result<()> {
    let engine = Engine::new()?;
    for (name, app) in &config.apps {
        engine.load(name, app)?;
    }
    Ok(())
}

/// The engine every app shares, with the linker of what every app is given.
#[derive(Clone)]
pub(crate) struct Engine {
    pub(crate) engine: Wasmtime,
    linker: Linker<State>,
}

/// An app's component, compiled and linked: how its instances that serve HTTP and those that
/// handle entries are made.
#[derive(Clone)]
pub(crate) struct Loaded {
    pub(crate) service: Option<ServicePre<State>>,
    pub(crate) watcher: Option<WatchServicePre<State>>,
}

impl Engine {
    /// Creates the engine, its linker, and the thread advancing its epoch every [`EPOCH`], which
    /// ends with the last clone of the engine.
    pub(crate) fn new() -> Result<Engine> {
        let refused = |source: wasmtime::Error| Error::Engine(source.into());
        let mut config = EngineConfig::new();
        config.epoch_interruption(true);
        let engine = Wasmtime::new(&config).map_err(refused)?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p3::cli::add_to_linker(&mut linker).map_err(refused)?;
        wasmtime_wasi::p3::clocks::add_to_linker(&mut linker).map_err(refused)?;
        wasmtime_wasi::p3::random::add_to_linker(&mut linker).map_err(refused)?;
        http_types::add_to_linker::<_, WasiHttp>(
            &mut linker,
            <State as wasmtime_wasi_http::WasiHttpView>::http,
        )
        .map_err(refused)?;
        keyvalue::add_to_linker(&mut linker).map_err(refused)?;
        blobstore::add_to_linker(&mut linker).map_err(refused)?;
        wasmtime_wasi_config::add_to_linker(&mut linker, State::config).map_err(refused)?;
        let weak = engine.weak();
        std::thread::Builder::new()
            .name("runner-epoch".into())
            .spawn(move || {
                while let Some(engine) = weak.upgrade() {
                    engine.increment_epoch();
                    drop(engine);
                    std::thread::sleep(EPOCH);
                }
            })
            .map_err(|source| Error::Engine(source.into()))?;
        Ok(Engine { engine, linker })
    }

    /// Compiles app `name`'s component and links it against what the runner implements and
    /// `app` grants.
    pub(crate) fn load(&self, name: &Name, app: &App) -> Result<Loaded> {
        let component = Component::from_file(&self.engine, &app.component).map_err(|source| {
            Error::Compile {
                app: name.clone(),
                path: app.component.clone(),
                source: source.into(),
            }
        })?;
        let ty = component.component_type();
        for (import, _) in ty.imports(&self.engine) {
            let granted = GRANTED.iter().find(|(start, _)| import.starts_with(start));
            match granted {
                Some((_, grant)) if !app.outgoing.contains(grant) => {
                    return Err(Error::Ungranted {
                        app: name.clone(),
                        import: import.to_owned(),
                        grant: *grant,
                    });
                }
                Some(_) => {}
                None if IMPLEMENTED.iter().any(|start| import.starts_with(start)) => {}
                None => {
                    return Err(Error::Unimplemented {
                        app: name.clone(),
                        import: import.to_owned(),
                    });
                }
            }
        }
        let link = |source: wasmtime::Error| Error::Link {
            app: name.clone(),
            source: source.into(),
        };
        let mut linker = self.linker.clone();
        if app.outgoing.contains(&Outgoing::Http) {
            http_client::add_to_linker::<_, WasiHttp>(
                &mut linker,
                <State as wasmtime_wasi_http::WasiHttpView>::http,
            )
            .map_err(link)?;
        }
        if app.outgoing.contains(&Outgoing::Sockets) {
            wasmtime_wasi::p3::sockets::add_to_linker(&mut linker).map_err(link)?;
        }
        let pre = linker.instantiate_pre(&component).map_err(link)?;
        let exports = |export: &str| {
            ty.exports(&self.engine)
                .any(|(name, _)| name.starts_with(export))
        };
        let service = exports(HANDLER)
            .then(|| ServicePre::new(pre.clone()))
            .transpose()
            .map_err(link)?;
        let watcher = exports(WATCHER)
            .then(|| WatchServicePre::new(pre))
            .transpose()
            .map_err(link)?;
        let unexported = |export| Error::Unexported {
            app: name.clone(),
            export,
        };
        if !app.ingress.is_empty() && service.is_none() {
            return Err(unexported(HANDLER));
        }
        if !app.watch.is_empty() && watcher.is_none() {
            return Err(unexported(WATCHER));
        }
        Ok(Loaded { service, watcher })
    }
}
