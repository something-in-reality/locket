//! [`Runner`]: the host's apps, served over the unit's client.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use client::Client;
use client::identity::Name;
use tokio::sync::{Mutex, watch};
use tokio::task::JoinSet;
use wasmtime_wasi_config::WasiConfigVariables;
use wasmtime_wasi_http::handler::ProxyHandler;

use crate::ALPN;
use crate::config::{App, Config};
use crate::engine::{Engine, Loaded};
use crate::error::{Error, Result};
use crate::http::{Ingress, Instances, Routes};
use crate::keyvalue::Tables;
use crate::state::Context;
use crate::watcher;

/// The host's apps in one engine, served over the unit's [`Client`]: each app's HTTP on [`ALPN`]
/// at the names of its ingress, and its watcher handed the entries of the buckets it watches.
///
/// Dropping the runner stops its client and its watchers, each entry being handled left
/// uncommitted, to be handed again when the app next runs.
pub struct Runner {
    client: Client,
    engine: Engine,
    tables: Tables,
    routes: watch::Sender<Arc<Routes>>,
    running: Mutex<BTreeMap<Name, Running>>,
}

/// An app the runner runs: its entry, its HTTP handler, and its watchers.
struct Running {
    app: App,
    service: Option<ProxyHandler<Instances>>,
    stop: watch::Sender<bool>,
    watchers: JoinSet<()>,
}

/// An app loaded, not yet running.
struct Prepared {
    context: Arc<Context>,
    loaded: Loaded,
}

impl std::fmt::Debug for Runner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Running")
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

impl Runner {
    /// Loads every app of `config`, connects the client `builder` makes, serving [`ALPN`], and
    /// starts the apps.
    ///
    /// # Errors
    ///
    /// The errors of [`check`](crate::check); [`Error::Credential`] if a secret an app reads is
    /// not among the runner's credentials; and [`Error::Connect`] if the client cannot join.
    pub async fn connect(builder: client::Builder, config: Config) -> Result<Runner> {
        let engine = Engine::new()?;
        let loaded = config
            .apps
            .iter()
            .map(|(name, app)| Ok((name.clone(), (app.clone(), engine.load(name, app)?))))
            .collect::<Result<Vec<_>>>()?;
        let (routes, receiver) = watch::channel(Arc::default());
        let topology = Arc::new(OnceLock::new());
        let ingress = Ingress::new(receiver, Arc::clone(&topology));
        let client = builder.accept(ALPN, ingress).connect().await;
        let client = client.map_err(Error::Connect)?;
        topology
            .set(client.topology())
            .expect("the topology is set once, after the client connects");
        let runner = Runner {
            tables: Tables::new(client.clone()),
            client,
            engine,
            routes,
            running: Mutex::default(),
        };
        let prepared = loaded
            .into_iter()
            .map(|(name, (app, loaded))| Ok((name.clone(), runner.prepare(name, app, loaded)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        runner
            .swap(&mut *runner.running.lock().await, prepared)
            .await;
        Ok(runner)
    }

    /// Returns the runner's client.
    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Runs the apps of `config`: each app whose entry changed is loaded, its watchers stopped
    /// between entries and started again, and the apps `config` lacks stopped. Nothing changes
    /// unless every app loads.
    ///
    /// # Errors
    ///
    /// The errors of [`check`](crate::check), and [`Error::Credential`] if a secret an app reads
    /// is not among the runner's credentials.
    pub async fn reload(&self, config: Config) -> Result<()> {
        let mut running = self.running.lock().await;
        let mut prepared = BTreeMap::new();
        for (name, app) in &config.apps {
            if running.get(name).is_some_and(|running| running.app == *app) {
                continue;
            }
            let loaded = self.engine.load(name, app)?;
            prepared.insert(
                name.clone(),
                self.prepare(name.clone(), app.clone(), loaded)?,
            );
        }
        let removed: Vec<Name> = running
            .keys()
            .filter(|name| !config.apps.contains_key(*name))
            .cloned()
            .collect();
        for name in removed {
            if let Some(app) = running.remove(&name) {
                app.stopped().await;
            }
        }
        self.swap(&mut running, prepared).await;
        Ok(())
    }

    /// Returns app `name`'s context: its settings with its secrets read from the runner's
    /// credentials, and the client of its outgoing requests where granted.
    fn prepare(&self, name: Name, app: App, loaded: Loaded) -> Result<Prepared> {
        let mut config: WasiConfigVariables = app.config.iter().collect();
        let credentials = std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from);
        for secret in &app.secrets {
            let path = credentials.clone().unwrap_or_default().join(secret);
            let value = std::fs::read_to_string(path).map_err(|source| Error::Credential {
                app: name.clone(),
                name: secret.clone(),
                source,
            })?;
            config.insert(secret, value);
        }
        let context = Context {
            name,
            app,
            config,
            tables: self.tables.clone(),
        };
        Ok(Prepared {
            context: Arc::new(context),
            loaded,
        })
    }

    /// Stops each running app `prepared` replaces, starts each of `prepared`, and routes each
    /// name of the apps' ingress to its app.
    async fn swap(
        &self,
        running: &mut BTreeMap<Name, Running>,
        prepared: BTreeMap<Name, Prepared>,
    ) {
        for (name, Prepared { context, loaded }) in prepared {
            if let Some(replaced) = running.remove(&name) {
                replaced.stopped().await;
            }
            let (stop, stopped) = watch::channel(false);
            let mut watchers = JoinSet::new();
            if let Some(pre) = &loaded.watcher {
                for topic in &context.app.watch {
                    watchers.spawn(watcher::watch(
                        self.engine.clone(),
                        pre.clone(),
                        Arc::clone(&context),
                        topic.clone(),
                        stopped.clone(),
                    ));
                }
            }
            let service = loaded.service.map(|pre| {
                let instances =
                    Instances::new(self.engine.engine.clone(), pre, Arc::clone(&context));
                ProxyHandler::new(instances)
            });
            let app = context.app.clone();
            running.insert(
                name,
                Running {
                    app,
                    service,
                    stop,
                    watchers,
                },
            );
        }
        let routes = running.values().flat_map(|running| {
            let names = running.service.iter().flat_map(|service| {
                running
                    .app
                    .ingress
                    .iter()
                    .map(|name| (name.clone(), service.clone()))
            });
            names.collect::<Vec<_>>()
        });
        self.routes.send_replace(Arc::new(routes.collect()));
    }
}

impl Running {
    /// Stops the app's watchers between entries and returns once each has returned.
    async fn stopped(mut self) {
        self.stop.send_replace(true);
        while self.watchers.join_next().await.is_some() {}
    }
}
