//! A store host's blob store deciding by an `Admission`, in process: its endpoint admits by the
//! admission and its tag protocol asks it of each tag, every endpoint on loopback.

use std::collections::{BTreeMap, BTreeSet};

use blob::{Store, Tags};
use control::admission::{self, Admission};
use control::{Declaration, Grant, Roles, Topology, Unit};
use identity::{Host, Locket, Name, Root, SecretKey, Seed};
use iroh_blobs::HashAndFormat;
use log::Prefix;
use net::{Endpoint, Loopback};
use tokio::sync::watch;

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Binds an endpoint under `key` on `network`, admitting by `admission`, with a store in memory
/// served on it.
async fn store(
    network: &Loopback,
    key: SecretKey,
    admission: &watch::Receiver<Admission>,
) -> (Endpoint, Store, iroh::protocol::Router) {
    let builder = net::Builder::new(key, None).loopback(network);
    let endpoint = builder
        .admit(admission::host(admission.clone(), [blob::ALPN, blob::TAG]))
        .bind()
        .await
        .expect("an endpoint");
    let store = Store::memory(&endpoint);
    let router = endpoint.router().accept(blob::ALPN, store.clone());
    let router = router.accept(blob::TAG, Tags::new(store.clone(), admission.clone()));
    (endpoint, store, router.spawn())
}

// The store host keeps what a unit tags under its granted prefix, fetched from the unit, and a
// host fetches it by hash; the unit's tag outside its grant is refused, and a stranger reaches
// neither the tag nor the blob.
#[tokio::test]
async fn the_store_tags_by_the_admission() {
    let locket: Seed<Locket> = Seed::<Root>::generate().child(&name("home"));
    let (server, dev): (Seed<Host>, Seed<Host>) =
        (locket.child(&name("server")), locket.child(&name("dev")));
    let runner = dev.unit(&name("runner"));
    let unit = Unit {
        host: dev.id(),
        name: name("runner"),
        id: runner.id(),
        grant: Grant {
            append: vec![Prefix::from_static("runner")],
            read: vec![Prefix::from_static("feed")],
            serves: Vec::new(),
        },
    };
    let roles = Roles::new(vec![name("server")]).expect("the roles");
    let hosts = BTreeMap::from([(name("server"), server.id()), (name("dev"), dev.id())]);
    let topology = Topology::new(hosts, roles, vec![unit]).expect("a topology");
    let declaration = Declaration::new(topology, BTreeMap::new()).expect("a declaration");
    let mut admission = Admission::new(locket.id());
    admission.declare(&declaration);
    let (_admission, admitted) = watch::channel(admission);

    let network = Loopback::default();
    let (host, kept, _host) = store(&network, server.endpoint_key(), &admitted).await;
    let (_, runner, _runner) = store(&network, runner.endpoint_key(), &admitted).await;
    let site = runner.add_slice(b"page").temp_tag().await.expect("a blob");
    let content = HashAndFormat::raw(site.hash());

    let granted = Prefix::from_static("runner/site");
    runner
        .tag_at(host.id(), &granted, [content])
        .await
        .expect("a granted tag");
    assert_eq!(
        kept.tagged(&granted).await.expect("the record"),
        BTreeSet::from([content])
    );
    let (_, dev, _dev) = store(&network, dev.endpoint_key(), &admitted).await;
    dev.fetch(content, [host.id()])
        .await
        .expect("a host's fetch");

    for refused in ["feed", "declaration", "runners"] {
        let prefix: Prefix = refused.parse().expect("a prefix");
        let tagged = runner.tag_at(host.id(), &prefix, [content]).await;
        assert!(
            matches!(tagged, Err(blob::Error::Tag { .. })),
            "{refused}: {tagged:?}"
        );
        assert!(kept.tagged(&prefix).await.expect("the record").is_empty());
    }

    let (_, stranger, _stranger) =
        store(&network, SecretKey::from_bytes(&[8; 32]), &admitted).await;
    let tagged = stranger.tag_at(host.id(), &granted, [content]).await;
    assert!(tagged.is_err(), "a stranger's tag");
    let fetched = stranger.fetch(content, [host.id()]).await;
    assert!(fetched.is_err(), "a stranger's fetch");
    assert_eq!(
        kept.tagged(&granted).await.expect("the record"),
        BTreeSet::from([content])
    );
}
