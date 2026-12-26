//! The apps of the host.

use std::{collections::BTreeMap, fs, sync::Arc};

use locket_core::{
    self as core, AppName, Argument, Configuration, Declared, Failed, HostName, Key, Log, Position,
    PublicKey, Signed, Switched,
};
use locket_runtime::{App, Runtime};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

use crate::{
    host,
    state::{Configurations, publish},
    web::{Addresses, Internet},
};

/// The apps that run on the host.
pub(crate) struct Apps<L: 'static, D: 'static> {
    pub(crate) host: HostName,
    pub(crate) runtime: Runtime<L, D, Internet>,
    pub(crate) running: BTreeMap<AppName, Running<L, D>>,
    pub(crate) addresses: watch::Sender<Addresses<L, D>>,
}

pub(crate) struct Running<L: 'static, D: 'static> {
    declared: core::App,
    app: Arc<App<L, D, Internet>>,
    _task: AbortOnDropHandle<()>,
}

impl<L: Log + 'static, D: Log + 'static> Apps<L, D> {
    /// Runs the apps and switches to the system of each configuration.
    pub(crate) async fn follow(mut self, locket: PublicKey, log: D) {
        let key = [Key::of::<Signed<Configuration>>("")];
        let current = log.read(&key, None).await.events.last().map(|event| event.position);
        let mut configurations = Configurations::default();
        let mut read = Position::from(0);
        loop {
            let page = log.read(&key, Some(read)).await;
            read = page.position;
            page.events.iter().for_each(|event| configurations.add(event, &locket));
            if Some(read) < current {
                continue;
            }
            let running = fs::canonicalize(host::RUNNING).unwrap_or_default();
            if let Some((position, declared)) = configurations.with_system(&self.host, &running) {
                self.run(&log, *position, declared).await;
            }
            if let Some(Configuration { number, hosts, .. }) = configurations.current()
                && let Some(system) = hosts.get(&self.host)
            {
                tokio::select! {
                    () = host::copy(system, &log) => {}
                    // A newer configuration takes the place of this one.
                    _ = log.read(&key, Some(read)) => continue,
                }
                let outcome = host::switch(&system.path).await;
                let (id, switched) = (self.host.to_string(), Switched { number: *number, outcome });
                publish(&log, &id, [(id.clone(), switched)].into()).await;
            }
        }
    }

    /// Runs the apps of the configuration at `position`, and no others.
    ///
    /// An app that has not changed continues, unless it has failed.
    async fn run(&mut self, log: &D, position: Position, configuration: &Configuration) {
        let apps = match configuration.declared.decode::<Declared>() {
            Ok(declared) => declared.apps,
            Err(error) => return tracing::error!("the apps can't be decoded: {error}"),
        };
        self.runtime.retain(position, &apps.keys().cloned().collect()).await;
        let failed = log.read(&[Key::of::<Failed>("")], None).await.events;
        let mut running = BTreeMap::new();
        for (name, declared) in apps.into_iter().filter(|(_, app)| app.hosts.contains(&self.host)) {
            let old = self.running.remove(&name).filter(|old| old.declared == declared);
            if let Some(old) = old
                && failed.iter().all(|event| event.key != Key::of::<Failed>(&name))
            {
                running.insert(name, old);
                continue;
            }
            let app = match self.runtime.load(name.clone(), &declared).await {
                Ok(app) => Arc::new(app),
                Err(error) => {
                    let failure = Failed { reason: format!("{error:#}"), event: None };
                    let id = name.to_string();
                    publish(log, &id, [(id.clone(), failure)].into()).await;
                    continue;
                }
            };
            let started = Arc::clone(&app);
            let task = tokio::spawn(async move { started.run(position).await });
            running.insert(name, Running { declared, app, _task: AbortOnDropHandle::new(task) });
        }
        self.running = running;
        let address = |app: &Running<L, D>| match app.declared.arguments.get("address") {
            Some(Argument::Setting(address)) => Some((address.clone(), Arc::clone(&app.app))),
            _ => None,
        };
        self.addresses.send_replace(self.running.values().filter_map(address).collect());
    }
}
