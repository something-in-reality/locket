//! [`Tags`]: beside the blob store, the host tags exactly the closures the folds name for it, and
//! fetches each one the store lacks.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{Host, Id};
use iroh::Endpoint;
use object::server::Store;
use protocol::Deploys;
use tokio::sync::watch;
use tracing::warn;

use super::Declarations;
use super::backoff::Backoff;
use super::install;

/// The longest a fetch of one closure takes.
const FETCH: Duration = Duration::from_hours(2);

/// The task that keeps the blob store's tags: the store, the endpoint it fetches with, and this
/// host.
#[derive(Debug)]
pub(crate) struct Tags {
    /// The blob store.
    pub(crate) store: Store,
    /// The host's endpoint.
    pub(crate) endpoint: Endpoint,
    /// This host.
    pub(crate) host: Id<Host>,
}

impl Tags {
    /// Reconciles on each change of the folds.
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(
        self,
        mut declarations: Declarations,
        mut deploys: watch::Receiver<Deploys>,
    ) -> Result<Infallible> {
        let mut backoff = Backoff::default();
        loop {
            let reconciled = self.reconcile(&declarations, &deploys).await;
            let changed = async {
                tokio::select! {
                    changed = declarations.changed() => changed,
                    changed = deploys.changed() => changed,
                }
                .context("a fold ended")
            };
            backoff.next("tags", reconciled, changed).await?;
        }
    }

    /// Tags exactly the closures [`Deploys::tags`] names for this host, then fetches each the
    /// store lacks from the providers and from the author of the newest `Declaration`.
    async fn reconcile(
        &self,
        declarations: &Declarations,
        deploys: &watch::Receiver<Deploys>,
    ) -> Result<()> {
        let (closures, providers) = {
            let declaration = declarations.borrow();
            let closures = declaration
                .as_ref()
                .map_or_else(BTreeSet::new, |declaration| {
                    deploys.borrow().tags(declaration, self.host)
                });
            let author = declaration.as_ref().map(|declaration| declaration.author);
            let providers = install::providers(declaration.as_ref(), author);
            (closures, providers)
        };
        self.store.tag(&closures).await?;
        let mut failed = None;
        for closure in closures {
            let fetch = self.store.fetch(closure, &self.endpoint, providers.clone());
            let fetched = tokio::time::timeout(FETCH, fetch)
                .await
                .with_context(|| format!("fetching closure {closure} outlasted {FETCH:?}"))
                .and_then(|fetched| fetched.with_context(|| format!("fetching closure {closure}")));
            if let Err(error) = fetched {
                warn!(error = format!("{error:#}"), "fetching a tagged closure");
                failed = Some(error);
            }
        }
        failed.map_or(Ok(()), Err)
    }
}
