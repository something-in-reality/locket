//! The keep loop, beside the blob store: hold exactly the closures `protocol::keep` names for this
//! host, and fetch each one the store lacks.

use std::convert::Infallible;
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{Bootstrap, Host, Id};
use iroh::Endpoint;
use object::server::Store;
use protocol::{Declaration, Deploys, Newest, Statuses};
use tokio::sync::watch;
use tracing::warn;

use super::install;
use super::pass::Backoff;

/// The longest a fetch of one closure takes.
const FETCH: Duration = Duration::from_hours(2);

/// The keep loop: the blob store, the endpoint it fetches with, this host, and the bootstrap
/// topology that names the holders before the log holds a `Declaration`.
#[derive(Debug)]
pub(crate) struct Keep {
    /// The blob store.
    pub(crate) store: Store,
    /// The host's endpoint.
    pub(crate) endpoint: Endpoint,
    /// This host.
    pub(crate) host: Id<Host>,
    /// The credential's bootstrap topology.
    pub(crate) bootstrap: Bootstrap,
}

impl Keep {
    /// Runs a pass on each change of the folds.
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(
        self,
        mut declarations: watch::Receiver<Newest<Declaration>>,
        mut deploys: watch::Receiver<Deploys>,
        mut statuses: watch::Receiver<Statuses>,
    ) -> Result<Infallible> {
        let mut backoff = Backoff::default();
        loop {
            let passed = self.pass(&declarations, &deploys, &statuses).await;
            let changed = async {
                tokio::select! {
                    changed = declarations.changed() => changed,
                    changed = deploys.changed() => changed,
                    changed = statuses.changed() => changed,
                }
                .context("a fold ended")
            };
            backoff.next("keep", passed, changed).await?;
        }
    }

    /// Tags exactly the closures `protocol::keep` names, then fetches each the store lacks from
    /// the holders and from the author of the newest `Declaration`.
    async fn pass(
        &self,
        declarations: &watch::Receiver<Newest<Declaration>>,
        deploys: &watch::Receiver<Deploys>,
        statuses: &watch::Receiver<Statuses>,
    ) -> Result<()> {
        let (closures, providers) = {
            let declarations = declarations.borrow();
            let closures = protocol::keep(
                &declarations,
                &deploys.borrow(),
                &statuses.borrow(),
                self.host,
            );
            let author = declarations.get().map(|declaration| declaration.author);
            let providers = install::providers(&declarations, &self.bootstrap, author);
            (closures, providers)
        };
        self.store.keep(&closures).await?;
        let mut failed = None;
        for closure in closures {
            let fetch = self.store.fetch(closure, &self.endpoint, providers.clone());
            let fetched = tokio::time::timeout(FETCH, fetch)
                .await
                .with_context(|| format!("fetching closure {closure} outlasted {FETCH:?}"))
                .and_then(|fetched| fetched.with_context(|| format!("fetching closure {closure}")));
            if let Err(error) = fetched {
                warn!(error = format!("{error:#}"), "keeping a closure");
                failed = Some(error);
            }
        }
        failed.map_or(Ok(()), Err)
    }
}
