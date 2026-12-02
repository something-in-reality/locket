//! [`Tags`]: beside the blob store, the host tags exactly the closures the folds name for it,
//! under the prefix that is this task's own, and fetches each one the store lacks.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{EndpointId, Host, Id};
use object::{Prefix, Store};
use protocol::{Closure, Folds};

use super::backoff::{Backoff, Reconcile};
use crate::install;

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
    store: Store,
    host: Id<Host>,
}

impl Tags {
    /// Returns the task for `store` on `host`.
    pub(crate) fn new(store: Store, host: Id<Host>) -> Self {
        Tags { store, host }
    }

    /// Reconciles on `folds`, waiting `backoff` after a failure ([`Backoff::run`]).
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(
        mut self,
        mut folds: Folds,
        mut backoff: Backoff,
    ) -> Result<Infallible> {
        backoff.run(&mut self, &mut folds).await
    }

    /// Fetches each of `closures` the store lacks from `providers`, each whatever became of the
    /// ones before.
    ///
    /// # Errors
    ///
    /// The first closure that failed to fetch, as a closure no provider has served yet does,
    /// with how many failed.
    async fn fetch(&self, closures: &BTreeSet<Closure>, providers: &[EndpointId]) -> Result<()> {
        let mut failed = Vec::new();
        for &closure in closures {
            let fetch = self
                .store
                .fetch(closure::content(closure), providers.to_vec());
            match tokio::time::timeout(FETCH, fetch).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => failed.push(
                    anyhow::Error::from(closure::Error::from(error))
                        .context(format!("failed to fetch closure `{closure}`")),
                ),
                Err(_) => failed.push(anyhow::anyhow!(
                    "timed out fetching closure `{closure}` after {FETCH:?}"
                )),
            }
        }
        let count = failed.len();
        match failed.into_iter().next() {
            None => Ok(()),
            Some(first) => Err(first.context(format!(
                "failed to fetch {count} of {} closures",
                closures.len()
            ))),
        }
    }
}

impl Reconcile for Tags {
    const TASK: &'static str = "tags";

    /// Tags exactly the closures the folds name for this host
    /// ([`protocol::fold::Ref::tags`]) under [`PREFIX`], then fetches each the store lacks from
    /// the newest `Declaration`'s providers ([`install::providers`]).
    async fn reconcile(&mut self, folds: &mut Folds) -> Result<()> {
        let (closures, providers) = {
            let folds = folds.borrow();
            let providers = folds.declaration().map(install::providers);
            (folds.tags(self.host), providers.unwrap_or_default())
        };
        let contents = closures.iter().copied().map(closure::content);
        tokio::time::timeout(TAG, self.store.tag(&PREFIX, contents))
            .await
            .with_context(|| format!("timed out tagging the closures after {TAG:?}"))??;
        self.fetch(&closures, &providers).await
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt as _;
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{Endpoint, RelayMode, SecretKey};
    use iroh_blobs::api::Tag;
    use iroh_blobs::hashseq::HashSeq;
    use iroh_blobs::{BlobFormat, Hash, HashAndFormat};
    use protocol::{Deploys, Progresses, Statuses};
    use tokio::sync::watch;
    use tokio::time::Instant;

    use super::*;
    use crate::tasks::transient;

    /// Binds an endpoint under the key of `seed` on loopback alone, finding others through
    /// `lookup`.
    async fn endpoint(seed: u8, lookup: &MemoryLookup) -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[seed; 32]))
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .expect("a loopback address")
            .address_lookup(lookup.clone())
            .bind()
            .await
            .expect("an endpoint")
    }

    /// Returns a provider serving a closure of one blob, with its router and the closure.
    async fn provider(lookup: &MemoryLookup) -> (Endpoint, Router, Store, Closure) {
        let endpoint = endpoint(1, lookup).await;
        let store = Store::memory(&endpoint);
        let blob = store
            .add_slice(b"a path's NAR")
            .temp_tag()
            .await
            .expect("a blob");
        let sequence: HashSeq = [blob.hash()].into_iter().collect();
        let root = store
            .add_bytes_with_opts((sequence.into_inner(), BlobFormat::HashSeq))
            .temp_tag()
            .await
            .expect("a hash sequence");
        let closure = Closure::from(*root.hash().as_bytes());
        store
            .tag(&PREFIX, [HashAndFormat::hash_seq(root.hash())])
            .await
            .expect("the closure tagged");
        let router = Router::builder(endpoint.clone())
            .accept(object::ALPN, store.clone())
            .spawn();
        (endpoint, router, store, closure)
    }

    // A provider that becomes reachable a few seconds after the first fetch: each fetch until
    // then fails as transient, which the driver tries again and logs at `debug`, and the next
    // fetches the closure.
    #[tokio::test(flavor = "multi_thread")]
    async fn closure_whose_provider_is_reached_late_fails_as_transient_until_fetched() {
        let (provider, _router, _store, closure) = provider(&MemoryLookup::new()).await;
        let lookup = MemoryLookup::new();
        let keeper = endpoint(2, &lookup).await;
        let host = keeper.id().to_string().parse().expect("an id");
        let tags = Tags::new(Store::memory(&keeper), host);
        let started = Instant::now();
        let closures = BTreeSet::from([closure]);
        let mut failures = 0;
        loop {
            if started.elapsed() > Duration::from_secs(3) {
                lookup.add_endpoint_info(provider.addr());
            }
            match tags.fetch(&closures, &[provider.id()]).await {
                Ok(()) => break,
                Err(error) => {
                    assert!(transient(&error), "{error:#}");
                    failures += 1;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the closure was never fetched"
            );
        }
        assert!(started.elapsed() >= Duration::from_secs(3));
        assert!(failures > 0);
    }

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
        let mut tags = Tags::new(store.clone(), host);
        let (_declared, declarations) = watch::channel(None);
        let (_deployed, deploys) = watch::channel(Deploys::default());
        let (_reported, statuses) = watch::channel(Statuses::default());
        let (_progressed, progresses) = watch::channel(Progresses::default());
        let mut folds = Folds::new(declarations, deploys, statuses, progresses);
        tags.reconcile(&mut folds).await.expect("the reconcile");

        let mut names = Vec::new();
        let mut listed = store.tags().list().await.expect("the tags");
        while let Some(tag) = listed.next().await {
            names.push(tag.expect("a tag").name);
        }
        assert_eq!(names, [Tag::from(format!("model/{}", model.hash()))]);
    }
}
