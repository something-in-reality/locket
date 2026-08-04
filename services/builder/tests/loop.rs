//! The loop's test: BUILD in, CLOSURE and DEPLOY out, with the durability
//! wait exercised against a second replica over a real wire. The chain is a
//! fake — the sandbox holds no nix — so what runs here is exactly the build
//! task's own code: the fold, the dueness derivation, the publishes, and the
//! wait watching the other object host pull the closure it was just told
//! about.

use std::str::FromStr;
use std::time::{Duration, Instant};

use anyhow::Result;
use belmont_log::fixture::Broker;
use belmont_log::{At, Log, ROOT_USER};
use builder::{BuildOutput, Deps, WaitConfig};
use iroh::{Endpoint, RelayMode, endpoint::presets};
use iroh_blobs::Hash;
use mesh::Handlers;
use object::{Peers, Policy, Retention, Store};
use protocol::{BUILD, Build, DEPLOY, Deploy, PathInfo, Topology};

async fn endpoint() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap()
}

async fn open(broker: &Broker) -> Log {
    Log::open(
        At::Local(broker.addr.to_string()),
        ROOT_USER,
        Broker::CREDENTIAL,
    )
    .await
    .unwrap()
}

/// A store's way to the log: a fresh connection per ask, exactly the
/// production shape.
fn dial(broker: &Broker) -> object::Dial {
    let addr = broker.addr;
    object::dial(move || Log::open(At::Local(addr.to_string()), ROOT_USER, Broker::CREDENTIAL))
}

async fn until(what: &str, mut ready: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The chain, faked at its boundary: one path per (host, revision), its NAR
/// entering the builder's store and its fact handcrafted — what the real
/// chain's build+sign+ingest results, without nix.
struct FakeBuild {
    store: Store,
    hosts: Vec<String>,
}

fn store_hash(host: &str, revision: &str) -> String {
    hex::encode(Hash::new(format!("{host}-{revision}")).as_bytes())[..32].to_string()
}

impl builder::Build for FakeBuild {
    async fn hosts(&self, _revision: &str) -> Result<Vec<String>> {
        Ok(self.hosts.clone())
    }

    async fn closure(
        &self,
        revision: &str,
        _topology: &Topology,
        host: &str,
    ) -> Result<BuildOutput> {
        let nar = format!("{host} at {revision} ").into_bytes().repeat(500);
        let held = self.store.blobs.add_bytes(nar.clone()).temp_tag().await?;
        let blob = held.hash();
        self.store
            .blobs
            .tags()
            .set(object::root_tag(&blob), blob)
            .await?;
        let store_hash = store_hash(host, revision);
        Ok(BuildOutput {
            toplevel: format!("/nix/store/{store_hash}-toplevel"),
            // This chain writes its own persistent tag above, so it hands the
            // build task nothing left to root.
            pins: object::ingest::Pins::default(),
            facts: vec![PathInfo {
                store_path: format!("/nix/store/{store_hash}-toplevel"),
                store_hash,
                nar_hash: "sha256-3HqjksZRNn6+KfY+8BAZXu3AmdR3Ndy+vlpYzw7wQi8=".into(),
                nar_size: nar.len() as u64,
                references: vec![],
                signatures: vec![format!("belmont-dev-builder:{host}")],
                ca: None,
                blob_hash: blob.to_string(),
            }],
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_loop_folds_a_build_into_closures_and_deploys() {
    let broker = Broker::start();

    // The builder is one of two object hosts — its store receives what it
    // builds; the other replica pulls over the wire before any Deploy exists.
    let dir_a = tempfile::tempdir().unwrap();
    let store_a = Store::open(
        dir_a.path(),
        Policy::new(dial(&broker), Retention::GraceDays(7)),
    )
    .await
    .unwrap();
    let ep_a = endpoint().await;
    let _router_a = Handlers::new()
        .route(object::ALPN, store_a.protocol())
        .serve(ep_a.clone())
        .unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let store_b = Store::open(
        dir_b.path(),
        Policy::new(dial(&broker), Retention::GraceDays(7)),
    )
    .await
    .unwrap();
    let ep_b = endpoint().await;
    let _router_b = Handlers::new()
        .route(object::ALPN, store_b.protocol())
        .serve(ep_b.clone())
        .unwrap();
    let folding = store_b.clone();
    let follow_log = open(&broker).await;
    tokio::spawn(async move { folding.follow(&follow_log).await });

    // The topology BUILD carries: both replicas, some log host.
    let topology = Topology::of(&[ep_a.id()], &[ep_a.id(), ep_b.id()]);
    let log = open(&broker).await;
    log.publish(
        BUILD,
        &Build {
            revision: "rev-1".into(),
            topology: Some(topology.clone()),
        },
    )
    .await
    .unwrap();

    // The build task, on connections of its own.
    let deps = Deps {
        endpoint: ep_a.clone(),
        store: store_a.clone(),
        publisher: open(&broker).await,
        build: FakeBuild {
            store: store_a.clone(),
            hosts: vec!["h1".into(), "h2".into()],
        },
        wait: WaitConfig {
            poll: Duration::from_millis(100),
            stall: Duration::from_secs(20),
        },
    };
    let task_log = open(&broker).await;
    tokio::spawn(async move {
        if let Err(e) = builder::follow(task_log, deps).await {
            eprintln!("the build task died: {e:#}");
        }
    });

    // The wait is real: the other replica is not pulling yet, so the build
    // task publishes the first closure's facts and then withholds every
    // Deploy.
    let reader = open(&broker).await;
    until("the closure facts never published", async || {
        !reader.replay(protocol::CLOSURE).await.unwrap().is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        reader.replay(DEPLOY).await.unwrap().is_empty(),
        "a deploy landed while an object host lacked the closure"
    );

    // The replica starts pulling — replicate's loop on a fast tick — and the
    // deploys follow.
    {
        let (store, ep) = (store_b.clone(), ep_b.clone());
        let peers = Peers::among([ep_a.addr(), ep_b.addr()], ep.id());
        assert!(peers.hosting());
        let (_peers_tx, peers_rx) = tokio::sync::watch::channel(peers);
        tokio::spawn(async move {
            loop {
                object::replicate::sync(&store, &ep, &peers_rx).await.ok();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }
    until("the deploys never landed", async || {
        reader.replay(DEPLOY).await.unwrap().len() >= 2
    })
    .await;
    let deploys: Vec<Deploy> = reader
        .replay(DEPLOY)
        .await
        .unwrap()
        .iter()
        .map(|event| event.decode().unwrap())
        .collect();
    assert_eq!(deploys.len(), 2);
    let mut hosts: Vec<&str> = deploys.iter().map(|d| d.host.as_str()).collect();
    hosts.sort_unstable();
    assert_eq!(hosts, ["h1", "h2"]);
    for deploy in &deploys {
        assert_eq!(deploy.revision, "rev-1");
        assert_eq!(
            deploy.closure,
            format!("/nix/store/{}-toplevel", store_hash(&deploy.host, "rev-1"))
        );
        // Topology is carried in the fact verbatim from the BUILD that named it.
        assert_eq!(deploy.topology.as_ref(), Some(&topology));
    }
    // The wait held: by each Deploy's publication the other replica held the
    // closure — the assertion is retrospective but the ordering is the build
    // task's, and a violated wait would have deployed before the fetch loop
    // could fetch.
    for deploy in &deploys {
        let hash = store_hash(&deploy.host, "rev-1");
        let blob = {
            let state = store_b.index.read().unwrap();
            Hash::from_str(&state.info(&hash).unwrap().blob_hash).unwrap()
        };
        assert!(store_b.blobs.blobs().has(blob).await.unwrap());
    }

    // A re-published BUILD of the same revision is already done: the
    // derivation skips it — settled before rev-2 enters, so the skip is
    // what this proves rather than newest-wins batch collapse.
    log.publish(
        BUILD,
        &Build {
            revision: "rev-1".into(),
            topology: Some(topology.clone()),
        },
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        reader.replay(DEPLOY).await.unwrap().len(),
        2,
        "rev-1's re-publication redeployed something"
    );

    // A new revision builds and deploys again.
    log.publish(
        BUILD,
        &Build {
            revision: "rev-2".into(),
            topology: Some(topology.clone()),
        },
    )
    .await
    .unwrap();
    until("rev-2 never deployed", async || {
        reader.replay(DEPLOY).await.unwrap().len() >= 4
    })
    .await;
    let deploys: Vec<Deploy> = reader
        .replay(DEPLOY)
        .await
        .unwrap()
        .iter()
        .map(|event| event.decode().unwrap())
        .collect();
    assert_eq!(deploys.len(), 4);
    assert!(deploys[2..].iter().all(|d| d.revision == "rev-2"));
}
