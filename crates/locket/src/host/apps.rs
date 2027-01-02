//! The apps of the host.

use std::{collections::BTreeMap, sync::Arc};

use locket_core::{
    AppName, Configuration, Declared, Event, Failed, HostName, Log, SecretKey, publish,
};
use locket_net::Net;
use locket_runtime::{App, Runtime};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

use super::{machine::Native, system, web::Internet};

/// The apps that run on the host.
pub(crate) struct Apps<L: 'static> {
    pub(crate) host: HostName,
    pub(crate) key: SecretKey,
    pub(crate) runtime: Arc<Runtime<L, Internet>>,
    pub(crate) running: Vec<AbortOnDropHandle<()>>,
    /// The same apps, for web requests.
    pub(crate) served: watch::Sender<Served<L>>,
}

/// The apps by their names.
pub(crate) type Served<L> = BTreeMap<AppName, Arc<App<L, Internet>>>;

impl<L: Log + 'static> Apps<L> {
    /// Runs the apps of the current configuration, and switches to its system.
    pub(crate) async fn follow(mut self, net: Net, log: L) {
        let (mut state, mut last) = (net.state().await, 0);
        loop {
            let current = state.wait_for(|state| state.number() > last).await;
            let current = current.ok().and_then(|state| state.configuration.clone());
            let Some((event, configuration)) = current else { return };
            last = configuration.number;
            self.run(&log, &event, &configuration).await;

            let Some(system) = configuration.hosts.get(&self.host) else { continue };
            tokio::select! {
                () = system::switch(&Native, &self.key, &self.host, last, system, &log) => {}
                // A newer configuration takes the place of this one.
                _ = state.wait_for(|state| state.number() > last) => {}
            }
        }
    }

    /// Runs the apps of the configuration, which `event` contains, and no others.
    ///
    /// An app that has not changed is not compiled again. An app that can't be loaded, for example
    /// because it needs a newer release, is published as failed until it can.
    async fn run(&mut self, log: &L, event: &Event, configuration: &Configuration) {
        let apps = match configuration.declared.decode::<Declared>() {
            Ok(declared) => declared.apps,
            Err(error) => return tracing::error!("the apps can't be decoded: {error}"),
        };
        self.running.clear();
        let mut served = Served::new();
        for (name, app) in &apps {
            let commands = self.runtime.commands(name.clone(), app.clone()).map(tokio::spawn);
            self.running.extend(commands.map(AbortOnDropHandle::new));
        }
        for (name, declared) in apps.into_iter().filter(|(_, app)| app.hosts.contains(&self.host)) {
            let id = format!("{name}/{}", self.host);
            let app = self.runtime.load(name.clone(), &declared, event).await;
            let failure = app.as_ref().err().map(|error| Failed { reason: format!("{error:#}") });
            publish(log, &id, failure.map(|it| (id.clone(), it)).into_iter().collect()).await;
            let Ok(app) = app.map(Arc::new) else { continue };
            served.insert(name, Arc::clone(&app));
            let task = tokio::spawn(async move { app.run().await });
            self.running.push(AbortOnDropHandle::new(task));
        }
        self.served.send_replace(served);
    }
}
