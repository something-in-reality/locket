//! The apps of the host.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use locket_core::{
    self as core, AppName, Author, Batch, Configuration, Credential, Declared, Failed, HostName,
    Key, Log, Outcome, Position, Signed, Switched,
};
use locket_runtime::{App, Runtime};
use tokio::{sync::watch, time::sleep};
use tokio_util::task::AbortOnDropHandle;

use super::state::publish;
use super::system;
use super::web::Internet;

/// The apps that run on the host.
pub(crate) struct Apps<L: 'static, D: 'static> {
    pub(crate) host: HostName,
    pub(crate) runtime: Runtime<L, D, Internet>,
    pub(crate) running: BTreeMap<AppName, Running<L, D>>,
    /// The same apps, for web requests.
    pub(crate) served: watch::Sender<Served<L, D>>,
}

/// The apps by their names.
pub(crate) type Served<L, D> = BTreeMap<AppName, Arc<App<L, D, Internet>>>;

pub(crate) struct Running<L: 'static, D: 'static> {
    declared: core::App,
    app: Arc<App<L, D, Internet>>,
    _task: AbortOnDropHandle<()>,
}

impl<L: Log + 'static, D: Log + 'static> Apps<L, D> {
    /// Runs the apps of the current configuration, and switches to its system.
    pub(crate) async fn follow(mut self, credential: Credential, log: D) {
        let key = [Key::of::<Signed<Configuration>>("")];
        let (mut current, mut after) = (None::<(Position, Configuration)>, None);
        loop {
            let page = log.read(&key, after).await;
            after = Some(page.position);
            for event in &page.events {
                let last = current.as_ref().map_or(0, |(_, configuration)| configuration.number);
                match Configuration::accept(event, &credential.locket, last) {
                    Some(configuration) => current = Some((event.position, configuration)),
                    None => {
                        tracing::warn!("the configuration at {} is not valid", event.position);
                    }
                }
            }
            let Some((position, configuration)) = &current else { continue };
            self.run(&log, *position, configuration).await;

            let Some(system) = configuration.hosts.get(&self.host) else { continue };
            let report = async |outcome| {
                let switched = Switched { number: configuration.number, outcome };
                let id = self.host.to_string();
                publish(&log, &id, [(id.clone(), switched)].into()).await;
            };
            let copied = async {
                let mut interval = Duration::from_secs(1);
                while let Err(error) = system::copy(system, &log).await {
                    let error = format!("the system can't be copied: {error:#}");
                    tracing::warn!("{error}");
                    if interval.as_secs() == 1 {
                        report(Outcome::Failed(error)).await;
                    }
                    sleep(interval).await;
                    interval = (2 * interval).min(Duration::from_secs(100));
                }
            };
            tokio::select! {
                () = copied => report(system::switch(system, &credential.key).await).await,
                // A newer configuration takes the place of this one.
                _ = log.read(&key, after) => {}
            }
        }
    }

    /// Runs the apps of the configuration at `position`, and no others.
    ///
    /// An app that has not changed continues, unless it has failed. An app that can't be loaded,
    /// for example because it needs a newer release, is published as failed until it can.
    async fn run(&mut self, log: &D, position: Position, configuration: &Configuration) {
        let apps = match configuration.declared.decode::<Declared>() {
            Ok(declared) => declared.apps,
            Err(error) => return tracing::error!("the apps can't be decoded: {error}"),
        };
        self.runtime.retain(position, &apps.keys().cloned().collect()).await;
        let failed = log.read(&[Key::of::<Failed>("")], None).await.events;
        let mut running = BTreeMap::new();
        for (name, declared) in apps.into_iter().filter(|(_, app)| app.hosts.contains(&self.host)) {
            let failure = failed.iter().find(|event| event.key == Key::of::<Failed>(&name));
            let old = self.running.remove(&name).filter(|old| old.declared == declared);
            if let (Some(old), None) = (old, failure) {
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
            // The apps publish their own failures.
            if let Some(event) = failure.filter(|it| it.author == Author::Host(self.host.clone())) {
                let mut batch = Batch::after(event.position);
                batch.publish::<Failed>(&name, None);
                drop(log.append(batch).await);
            }
            let started = Arc::clone(&app);
            let task = tokio::spawn(async move { started.run(position).await });
            running.insert(name, Running { declared, app, _task: AbortOnDropHandle::new(task) });
        }
        self.running = running;
        let served = self.running.iter().map(|(name, it)| (name.clone(), Arc::clone(&it.app)));
        self.served.send_replace(served.collect());
    }
}
