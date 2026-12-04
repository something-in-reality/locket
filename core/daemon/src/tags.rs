//! [`keep`]: a store host's blob store tags exactly the closures the folds name for it, under
//! [`control::CLOSURES`], and fetches each one it lacks.

use std::time::Duration;

use anyhow::{Context as _, Result};
use blob::Store;
use control::Folds;
use identity::{Host, Id};

use crate::converge::providers;

/// The longest the blob store takes to set its tags.
const TAG: Duration = Duration::from_mins(1);

/// The longest a fetch of one closure takes.
const FETCH: Duration = Duration::from_hours(2);

/// Tags in `store` exactly the closures `folds` name for `host` ([`control::fold::Ref::tags`]),
/// then fetches each the store lacks from the newest `Declaration`'s providers, each whatever
/// became of the ones before.
///
/// # Errors
///
/// The store failing to tag, and the first closure that failed to fetch, with how many failed.
pub(crate) async fn keep(store: &Store, host: Id<Host>, folds: &Folds) -> Result<()> {
    let (closures, providers) = {
        let folds = folds.borrow();
        let providers = folds.declaration().map(providers);
        (folds.tags(host), providers.unwrap_or_default())
    };
    let contents = closures.iter().copied().map(closure::content);
    tokio::time::timeout(TAG, store.tag(&control::CLOSURES, contents))
        .await
        .with_context(|| format!("timed out tagging the closures after {TAG:?}"))??;
    let mut failed = Vec::new();
    for &closure in &closures {
        let fetch = store.fetch(closure::content(closure), providers.clone());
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use control::{Build, Closure, Declaration, Grant, Roles, Topology, Unit};
    use identity::{Name, SecretKey};
    use iroh_blobs::Hash;
    use log::Record;
    use net::{Endpoint, Loopback};

    use super::*;

    /// Binds an endpoint under the key of `seed` on `network`.
    async fn bind(seed: u8, network: &Loopback) -> Endpoint {
        let key = SecretKey::from_bytes(&[seed; 32]);
        let bound = net::Builder::new(key, None).loopback(network).bind().await;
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

    // A store host whose provider it reaches only later: each keep until then fails, and the one
    // after keeps the closure.
    #[tokio::test(flavor = "multi_thread")]
    async fn closure_whose_provider_is_reached_late_fails_until_fetched() {
        let network = Loopback::default();
        let host = bind(1, &network).await;
        let provider = bind(2, &Loopback::default()).await;
        let held = Store::memory(&provider);
        let blob = held.add_slice(b"system").temp_tag().await.expect("a blob");
        let root = held.add_hash_seq([blob.hash()]).temp_tag().await;
        let closure = closure::from_hash(root.expect("a hash sequence").hash());
        let tagged = held
            .tag(&control::CLOSURES, [closure::content(closure)])
            .await;
        tagged.expect("the closure tagged");
        let _router = provider.router().accept(blob::ALPN, held.clone()).spawn();

        let id: Id<Host> = host.id().to_string().parse().expect("an id");
        let declaration = declaration(id, &provider, closure);
        let folds = Folds::of(
            Some(declaration),
            Default::default(),
            Default::default(),
            Default::default(),
        );
        let store = Store::memory(&host);
        keep(&store, id, &folds)
            .await
            .expect_err("an unreached provider");
        network.join(&provider);
        keep(&store, id, &folds).await.expect("the closure fetched");
        let kept = store.tagged(&control::CLOSURES).await.expect("the tags");
        assert!(kept.contains(&closure::content(closure)));
        let fetched = store.blobs().has(Hash::from(blob.hash())).await;
        assert!(fetched.expect("the store answers"));
    }
}
