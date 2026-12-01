//! [`Tags`]: beside the blob store, the host tags exactly the closures the folds name for it,
//! under the prefix that is this task's own, and fetches each one the store lacks.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::{EndpointId, Host, Id};
use object::{Prefix, Store};
use protocol::Closure;
use tokio::time::Instant;
use tracing::{debug, warn};

use super::Folds;
use super::backoff::{Backoff, Reconcile, transient};
use crate::install;

/// The prefix of the tags this task keeps: a closure's tag is `closure/<hash>`. The store's other
/// consumers tag under prefixes of their own, which this task leaves alone.
const PREFIX: Prefix = Prefix::from_static("closure");

/// The longest the blob store takes to set its tags.
const TAG: Duration = Duration::from_mins(1);

/// The longest a fetch of one closure takes.
const FETCH: Duration = Duration::from_hours(2);

/// How long no provider may send any of a closure before its fetch has failed: the 300 s a
/// `belmont` process provides each closure its `Declaration` names while it waits for an object
/// host to hold it, in which the process is first reached through a relay. Until then a fetch no
/// provider has served is tried again on the backoff, and logged at `debug`.
const REACH: Duration = Duration::from_secs(300);

/// The task that keeps the blob store's tags: the store, this host, how long a closure may go
/// unserved, and since when each closure no provider has served was first found so, with
/// whether its failure is logged.
#[derive(Debug)]
pub(crate) struct Tags {
    store: Store,
    host: Id<Host>,
    reach: Duration,
    unserved: BTreeMap<Closure, (Instant, bool)>,
}

/// What a fetch left: every closure fetched, or some that no provider has served yet within
/// [`REACH`], which the reconcile tries again after a wait.
#[derive(Debug, PartialEq, Eq)]
enum Fetched {
    All,
    Waiting,
}

impl Tags {
    /// Returns the task for `store` on `host`.
    pub(crate) fn new(store: Store, host: Id<Host>) -> Self {
        Tags {
            store,
            host,
            reach: REACH,
            unserved: BTreeMap::new(),
        }
    }

    /// Reconciles on `folds` ([`Backoff::run`]).
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(mut self, mut folds: Folds) -> Result<Infallible> {
        Backoff::default().run(&mut self, &mut folds).await
    }

    /// Fetches each of `closures` the store lacks from `providers`. A closure no provider sends
    /// any of is waited for until [`REACH`] has passed since it was first found so, and is then a
    /// failure, logged once; every other failure is logged ([`transient`]) and fails the
    /// reconcile.
    async fn fetch(
        &mut self,
        closures: &BTreeSet<Closure>,
        providers: &[EndpointId],
    ) -> Result<Fetched> {
        self.unserved
            .retain(|closure, _| closures.contains(closure));
        let (mut failed, mut waiting) = (None, false);
        for &closure in closures {
            let fetch = self
                .store
                .fetch(closure::content(closure), providers.to_vec());
            let fetched = tokio::time::timeout(FETCH, fetch).await;
            let error = match fetched {
                Ok(Ok(())) => {
                    self.unserved.remove(&closure);
                    continue;
                }
                Ok(Err(error @ object::Error::Unserved { .. })) => {
                    let (since, logged) = self
                        .unserved
                        .entry(closure)
                        .or_insert((Instant::now(), false));
                    if since.elapsed() < self.reach {
                        debug!(%closure, %error, "no provider has served a tagged closure yet");
                        waiting = true;
                        continue;
                    }
                    let error = anyhow::Error::from(error).context(format!(
                        "closure `{closure}` unserved for {:?}",
                        self.reach
                    ));
                    if !std::mem::replace(logged, true) {
                        warn!(error = %format_args!("{error:#}"), "failed to fetch a tagged closure");
                    }
                    failed = Some(error);
                    continue;
                }
                Ok(Err(error)) => anyhow::Error::from(closure::Error::from(error))
                    .context(format!("failed to fetch closure `{closure}`")),
                Err(_) => anyhow::anyhow!("timed out fetching closure `{closure}` after {FETCH:?}"),
            };
            if transient(&error) {
                debug!(error = %format_args!("{error:#}"), "failed to fetch a tagged closure");
            } else {
                warn!(error = %format_args!("{error:#}"), "failed to fetch a tagged closure");
            }
            failed = Some(error);
        }
        match (failed, waiting) {
            (Some(error), _) => Err(error),
            (None, true) => Ok(Fetched::Waiting),
            (None, false) => Ok(Fetched::All),
        }
    }
}

impl Reconcile for Tags {
    const TASK: &'static str = "tags";

    /// Tags exactly the closures the folds name for this host ([`protocol::Folds::tags`]) under
    /// [`PREFIX`], then fetches each the store lacks from the providers and from the author of
    /// the newest `Declaration`. While a closure waits for its first provider
    /// ([`Fetched::Waiting`]), it reads the folds, tags and fetches again after a backoff's wait.
    async fn reconcile(&mut self, folds: &mut Folds) -> Result<()> {
        let mut waits = Backoff::default();
        loop {
            let (closures, providers) = match folds.declaration() {
                Some(declaration) => {
                    let providers = install::providers(&declaration).chain([declaration.author]);
                    let host = self.host;
                    let closures = folds.read(&declaration, |folds| folds.tags(host));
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
            .with_context(|| format!("timed out tagging the closures after {TAG:?}"))??;
            match self.fetch(&closures, &providers).await? {
                Fetched::All => return Ok(()),
                Fetched::Waiting => waits.wait().await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures_util::StreamExt as _;
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{Endpoint, RelayMode, SecretKey};
    use iroh_blobs::api::Tag;
    use iroh_blobs::hashseq::HashSeq;
    use iroh_blobs::{BlobFormat, Hash, HashAndFormat};
    use protocol::{Deploys, Statuses};
    use tokio::sync::watch;
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::*;

    /// Counts the events at `warn`.
    struct Warnings(Arc<AtomicUsize>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() == tracing::Level::WARN {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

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

    // A provider that becomes reachable a few seconds after the first fetch: each reconcile until
    // then waits and logs nothing, and the next fetches the closure.
    #[tokio::test(flavor = "multi_thread")]
    async fn closure_whose_provider_is_reached_late_is_fetched_without_a_warning() {
        let warnings = Arc::new(AtomicUsize::new(0));
        let layer = Warnings(Arc::clone(&warnings));
        let _subscriber =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
        let (provider, _router, _store, closure) = provider(&MemoryLookup::new()).await;
        let lookup = MemoryLookup::new();
        let keeper = endpoint(2, &lookup).await;
        let host = keeper.id().to_string().parse().expect("an id");
        let mut tags = Tags::new(Store::memory(&keeper), host);
        let started = Instant::now();
        let closures = BTreeSet::from([closure]);
        loop {
            if started.elapsed() > Duration::from_secs(3) {
                lookup.add_endpoint_info(provider.addr());
            }
            match tags
                .fetch(&closures, &[provider.id()])
                .await
                .expect("no failure")
            {
                Fetched::All => break,
                Fetched::Waiting => tokio::time::sleep(Duration::from_secs(1)).await,
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the closure was never fetched"
            );
        }
        assert!(started.elapsed() >= Duration::from_secs(3));
        assert_eq!(warnings.load(Ordering::SeqCst), 0);
    }

    // A provider that never answers: the reconciles wait until the bound, then fail, and the
    // failure is logged once.
    #[tokio::test(flavor = "multi_thread")]
    async fn closure_no_provider_serves_fails_once_at_the_bound() {
        let warnings = Arc::new(AtomicUsize::new(0));
        let layer = Warnings(Arc::clone(&warnings));
        let _subscriber =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
        let (provider, _router, _store, closure) = provider(&MemoryLookup::new()).await;
        let keeper = endpoint(2, &MemoryLookup::new()).await;
        let host = keeper.id().to_string().parse().expect("an id");
        let mut tags = Tags::new(Store::memory(&keeper), host);
        tags.reach = Duration::from_secs(3);
        let closures = BTreeSet::from([closure]);
        let started = Instant::now();
        let mut outcomes = Vec::new();
        while started.elapsed() < Duration::from_secs(6) {
            let fetched = tags.fetch(&closures, &[provider.id()]).await;
            outcomes.push((started.elapsed(), fetched.is_err()));
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let first = outcomes
            .iter()
            .position(|(_, failed)| *failed)
            .expect("a failure");
        assert!(outcomes[first].0 >= tags.reach, "{outcomes:?}");
        assert!(
            outcomes[first..].iter().all(|(_, failed)| *failed),
            "{outcomes:?}"
        );
        assert!(outcomes.len() - first > 1, "{outcomes:?}");
        assert_eq!(warnings.load(Ordering::SeqCst), 1);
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
        let mut folds = Folds::new(declarations, deploys, statuses);
        tags.reconcile(&mut folds).await.expect("the reconcile");

        let mut names = Vec::new();
        let mut listed = store.tags().list().await.expect("the tags");
        while let Some(tag) = listed.next().await {
            names.push(tag.expect("a tag").name);
        }
        assert_eq!(names, [Tag::from(format!("model/{}", model.hash()))]);
    }
}
