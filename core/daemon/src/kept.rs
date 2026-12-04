//! [`keep`]: a store host keeps what its copy of the log names ([`blob::Kept`]): the content each
//! entry of a topic with the segment `blobs` names, and the core's closures
//! ([`control::fold::Ref::blobs`]), tagged in its blob store and fetched from each name's provider.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context as _, Result};
use blob::{Kept, Store};
use control::Folds;
use control::fold::Ref;
use futures_util::StreamExt as _;
use identity::{EndpointId, Report};
use log::Offset;
use log::server::Server;
use net::Backoff;
use tracing::warn;

use crate::supervisor::changed;

/// The most records of the log's store read before what they name is kept.
const BATCH: usize = 1024;

/// The longest a fetch of one content takes.
const FETCH: Duration = Duration::from_hours(2);

/// The longest wait before a failed fetch is tried again.
const LONGEST: Duration = Duration::from_mins(1);

/// Keeps in `store` what the copy of the log in `server`'s store names, with what `folds` name for
/// the core ([`named`]), as either changes: tags exactly that ([`Store::keep`]), and fetches each
/// content the store lacks from the provider that names it, then from the topology's providers.
/// While a fetch fails, as of a provider that is away, all are fetched again after a wait doubling
/// from `backoff` to a minute, whether or not what the log names changes.
///
/// # Errors
///
/// The store failing to tag, the log's store failing to read or its records ending, and the folds
/// ending.
pub(crate) async fn keep(
    store: &Store,
    server: &Server,
    folds: &mut Folds,
    backoff: Duration,
) -> Result<()> {
    let mut records = server.records(Offset::default()).ready_chunks(BATCH);
    let mut entries = Kept::default();
    let mut waits = Backoff::new(backoff, LONGEST);
    loop {
        let (kept, providers) = {
            let folds = folds.borrow();
            let newest = folds.declaration();
            let providers = newest.map(|newest| newest.payload.topology().providers());
            (named(&entries, &folds), providers.unwrap_or_default())
        };
        let tagged = store.keep(&kept).await;
        tagged.context("failed to tag what the log names")?;
        let retry = if fetch(store, &kept, &providers).await {
            waits.reset();
            None
        } else {
            Some(waits.next())
        };
        tokio::select! {
            read = records.next() => {
                for record in read.context("log store's records ended")? {
                    let (topic, record) = record.context("failed to read the log's store")?;
                    entries.insert_record(&topic, &record);
                }
            }
            changed = changed(folds) => changed?,
            () = tokio::time::sleep(retry.unwrap_or_default()), if retry.is_some() => {}
        }
    }
}

/// Returns what a store host keeps: `entries`, what the entries of topics with the segment `blobs`
/// name, with what `folds` name for the core.
fn named(entries: &Kept, folds: &Ref<'_>) -> Kept {
    let mut kept = entries.clone();
    kept.append(&mut folds.blobs());
    kept
}

/// Fetches into `store` each content `kept` names, from its provider and then `providers`, each
/// whatever became of the ones before, and returns whether every one is held. Each failure is
/// logged.
async fn fetch(store: &Store, kept: &Kept, providers: &BTreeSet<EndpointId>) -> bool {
    let mut held = true;
    for (content, provider) in kept.contents() {
        let others = providers.iter().copied().filter(|other| *other != provider);
        let fetch = store.fetch(content, std::iter::once(provider).chain(others));
        match tokio::time::timeout(FETCH, fetch).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                warn!(hash = %content.hash, error = %Report::new(&error), "failed to fetch named content");
                held = false;
            }
            Err(_) => {
                warn!(hash = %content.hash, bound = ?FETCH, "timed out fetching named content");
                held = false;
            }
        }
    }
    held
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use blob::Content;
    use control::{Build, Closure, Declaration, Grant, Roles, Topology, Unit};
    use identity::{Format as _, Host, Id, Name, SecretKey};
    use log::{Batch, Entry, Record, Topic};
    use net::{Endpoint, Loopback};

    use super::*;
    use crate::testing::led;

    /// The longest a test waits for the store to hold what is named.
    const WAIT: Duration = Duration::from_secs(30);

    /// Binds an endpoint under the key of `seed` on `network`, admitting every peer.
    async fn bind(seed: u8, network: &Loopback) -> Endpoint {
        let key = SecretKey::from_bytes(&[seed; 32]);
        let builder = net::Builder::new(key, None).loopback(network);
        let bound = builder.admit(net::Open).bind().await;
        bound.expect("an endpoint")
    }

    /// Returns a `Declaration` that makes `host` its one store host and builds it from `closure`,
    /// as `author` declares it.
    fn declaration(host: Id<Host>, author: &Endpoint, closure: Closure) -> Record<Declaration> {
        let name: Name = "host".parse().expect("a name");
        let roles = Roles::new(vec![name.clone()]).expect("the roles");
        let out: nix::StorePath = "/nix/store/00000000000000000000000000000000-system"
            .parse()
            .expect("a path");
        let drv = format!("{out}.drv").parse().expect("a path");
        let build = Build {
            derivation: nix::test_utils::derivation(drv, out),
            closure,
            platform: nix::Platform::CURRENT,
        };
        let builder = Unit {
            host,
            name: Unit::BUILDER.parse().expect("a name"),
            id: author.id().to_string().parse().expect("an id"),
            grant: Grant::default(),
        };
        let hosts = BTreeMap::from([(name, host)]);
        let topology = Topology::new(hosts, roles, vec![builder]).expect("a topology");
        let payload = Declaration::new(topology, BTreeMap::from([(host, build)]));
        Record {
            offset: 0.into(),
            time: "2026-11-18T09:00:00Z".parse().expect("a time"),
            author: author.id(),
            payload: payload.expect("a declaration"),
        }
    }

    /// Returns the record of an entry `key` naming `content`, as `author` appends it.
    fn entry(key: &str, content: Content, author: EndpointId) -> Record<Vec<u8>> {
        let value = Some(content.encode().into());
        let entry = Entry {
            key: key.to_owned(),
            value,
        };
        Record {
            offset: 1.into(),
            time: "2026-11-18T09:00:00Z".parse().expect("a time"),
            author,
            payload: entry.encode(),
        }
    }

    // What a store host keeps is what the entries of a `blobs` topic name with the core's closures:
    // the declaration's, provided by its operator, beside a unit's photo, provided by the unit.
    #[tokio::test]
    async fn entries_are_kept_with_the_cores_closures() {
        let (host, author) = (
            bind(1, &Loopback::default()).await,
            bind(2, &Loopback::default()).await,
        );
        let id: Id<Host> = host.id().to_string().parse().expect("an id");
        let closure = Closure::from(iroh_blobs::Hash::new(b"system"));
        let declared = declaration(id, &author, closure);
        let folds = Folds::of(
            Some(declared),
            Default::default(),
            Default::default(),
            Default::default(),
        );
        let photo = Content::from(iroh_blobs::Hash::new(b"a photo"));
        let unit = SecretKey::from_bytes(&[3; 32]).public();
        let mut entries = Kept::default();
        let topic: Topic = "site/blobs/photos".parse().expect("a topic");
        entries.insert_record(&topic, &entry("one", photo, unit));

        let kept = named(&entries, &folds.borrow());
        let contents: Vec<_> = kept.contents().collect();
        assert_eq!(contents.len(), 2, "{contents:?}");
        assert!(contents.contains(&(photo, unit)));
        assert!(contents.contains(&(Content::from(closure.content()), author.id())));
    }

    // A blob an entry names whose provider the store host cannot reach yet is fetched once the
    // provider is reached, with no change of what the log names.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_named_blob_whose_provider_is_away_is_fetched_once_it_is_reached() {
        let state = tempfile::tempdir().expect("a directory");
        let network = Loopback::default();
        let host = bind(1, &network).await;
        let provider = bind(2, &Loopback::default()).await;
        let held = Store::memory(&provider);
        let blob = held.add_slice(b"a photo").temp_tag().await.expect("a blob");
        let _router = provider.router().accept(blob::ALPN, held.clone()).spawn();

        let server = led(&state.path().join("log"), &host).await;
        let photo = Entry {
            key: "one".to_owned(),
            value: Some(Content::from(blob.hash()).encode().into()),
        };
        let topic: Topic = "site/blobs/photos".parse().expect("a topic");
        let writer = server.client(&provider).writer();
        let appended = writer.commit(Batch::new().put_on(topic, &photo)).await;
        appended.expect("the entry");
        let mut folds = Folds::fold(&server.client(&host)).await.expect("the folds");
        let store = Store::memory(&host);
        let keeping = {
            let (store, server) = (store.clone(), server.clone());
            tokio::spawn(async move {
                keep(&store, &server, &mut folds, Duration::from_millis(10)).await
            })
        };

        let has = || async {
            store
                .blobs()
                .has(blob.hash())
                .await
                .expect("the store answers")
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!has().await, "fetched from an unreached provider");
        network.join(&provider);
        // The store answers an observation of its own endpoint once it holds the blob whole.
        tokio::time::timeout(WAIT, store.await_completion(blob.hash(), host.id()))
            .await
            .expect("the blob fetched")
            .expect("the store holds the blob");
        keeping.abort();
    }
}
