//! [`Tags`]: beside the blob store, the host tags exactly the closures the folds name for it,
//! under the prefix that is this task's own, and fetches each one the store lacks.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{Host, Id};
use object::{Prefix, Store};
use protocol::{Declarations, Deploys};
use tokio::sync::watch;
use tracing::warn;

use super::backoff::Backoff;
use super::install;

/// The prefix of the tags this task keeps: a closure's tag is `closure/<hash>`. The store's other
/// consumers tag under prefixes of their own, which this task leaves alone.
const PREFIX: Prefix = Prefix::from_static("closure");

/// The longest the blob store takes to set its tags.
const TAG: Duration = Duration::from_mins(1);

/// The longest a fetch of one closure takes.
const FETCH: Duration = Duration::from_hours(2);

/// The task that keeps the blob store's tags: the store and this host.
#[derive(Debug)]
pub(crate) struct Tags {
    /// The blob store.
    pub(crate) store: Store,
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

    /// Tags exactly the closures [`Deploys::tags`] names for this host under [`PREFIX`], then
    /// fetches each the store lacks from the providers and from the author of the newest
    /// `Declaration`.
    async fn reconcile(
        &self,
        declarations: &Declarations,
        deploys: &watch::Receiver<Deploys>,
    ) -> Result<()> {
        let (closures, providers) = match declarations.borrow().as_ref() {
            Some(declaration) => {
                let providers = install::providers(declaration).chain([declaration.author]);
                let closures = deploys.borrow().tags(declaration, self.host);
                (closures, providers.collect::<Vec<_>>())
            }
            None => (BTreeSet::new(), Vec::new()),
        };
        tokio::time::timeout(
            TAG,
            self.store
                .tag(&PREFIX, closures.iter().copied().map(closure::content)),
        )
        .await
        .with_context(|| format!("tagging the closures outlasted {TAG:?}"))??;
        let mut failed = None;
        for closure in closures {
            let fetch = self
                .store
                .fetch(closure::content(closure), providers.clone());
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

#[cfg(test)]
mod tests {
    use futures_util::StreamExt as _;
    use iroh::endpoint::presets;
    use iroh::{Endpoint, RelayMode};
    use iroh_blobs::api::Tag;
    use iroh_blobs::{Hash, HashAndFormat};

    use super::*;

    // The store holds a closure the folds no longer name and a blob another consumer tagged under
    // its own prefix. A reconcile removes the closure's tag and leaves the other consumer's.
    #[tokio::test]
    async fn reconcile_removes_only_the_tags_of_its_prefix() {
        let endpoint = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind()
            .await
            .expect("an endpoint");
        let store = Store::memory(&endpoint);
        let model = store.add_slice(b"model").temp_tag().await.expect("a blob");
        store
            .tag(&Prefix::from_static("model"), [model.hash()])
            .await
            .expect("the model tagged");
        store
            .tag(&PREFIX, [HashAndFormat::hash_seq(Hash::new(b"stale"))])
            .await
            .expect("a closure tagged");
        let host = endpoint.id().to_string().parse().expect("an id");
        let tags = Tags {
            store: store.clone(),
            host,
        };
        let (_declared, declarations) = watch::channel(None);
        let (_deployed, deploys) = watch::channel(Deploys::default());
        tags.reconcile(&declarations, &deploys)
            .await
            .expect("the reconcile");

        let mut names = Vec::new();
        let mut listed = store.tags().list().await.expect("the tags");
        while let Some(tag) = listed.next().await {
            names.push(tag.expect("a tag").name);
        }
        assert_eq!(names, [Tag::from(format!("model/{}", model.hash()))]);
    }
}
