//! The keep loop, beside the blob store: tag exactly the closures the newest declaration keeps
//! for this host, and fetch each one the store lacks.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{Host, Id};
use iroh::Endpoint;
use object::server::Store;
use protocol::{Deploys, Statuses};
use tokio::sync::watch;
use tracing::warn;

use super::Declarations;
use super::install;
use super::pass::Backoff;

/// The longest a fetch of one closure takes.
const FETCH: Duration = Duration::from_hours(2);

/// The keep loop: the blob store, the endpoint it fetches with, and this host.
#[derive(Debug)]
pub(crate) struct Keep {
    /// The blob store.
    pub(crate) store: Store,
    /// The host's endpoint.
    pub(crate) endpoint: Endpoint,
    /// This host.
    pub(crate) host: Id<Host>,
}

impl Keep {
    /// Runs a pass on each change of the folds.
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(
        self,
        mut declarations: Declarations,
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

    /// Tags exactly the closures the newest `Declaration` keeps for this host, then fetches each
    /// the store lacks from the providers and from the author of the newest `Declaration`.
    async fn pass(
        &self,
        declarations: &Declarations,
        deploys: &watch::Receiver<Deploys>,
        statuses: &watch::Receiver<Statuses>,
    ) -> Result<()> {
        let (closures, providers) = {
            let declaration = declarations.borrow();
            let closures = declaration
                .as_ref()
                .map_or_else(BTreeSet::new, |declaration| {
                    let (deploys, statuses) = (deploys.borrow(), statuses.borrow());
                    declaration.payload.keep(&deploys, &statuses, self.host)
                });
            let author = declaration.as_ref().map(|declaration| declaration.author);
            let providers = install::providers(declaration.as_ref(), author);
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
