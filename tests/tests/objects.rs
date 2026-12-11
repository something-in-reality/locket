//! Objects: content kept by its hash on the hosts of the role `object`, named by an event of its
//! container, read in ranges, and kept while the log names it.

use std::assert_matches;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use kernel::Message;
use locket_test::{Consent, Exit, LOCKET, Sim, seeds};
use log::Put;
use schema::declaration::Mode;
use schema::object::{Object, Read, Write};
use schema::test::{CLOUD, GUEST};
use schema::{Name, Principal, TopicName};

/// A locket of two hosts of the role `object`: `cloud`, which holds the log, and `guest`, which
/// builds.
const OBJECTS: &str = r#"
[locket]
name = "test"

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder", "object"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object"]
modules = ["base"]
users = []
"#;

/// The canonical locket whose `cloud` keeps its objects in the bucket `objects` of the stand-in
/// Google Cloud's account `acme`.
const BUCKETED: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
machine = { google-cloud = { account = "acme", zone = "australia-southeast1-b", machine-type = "c4a-standard-1" } }
roles = ["log", "object", "edge"]
objects = { google-cloud = { account = "acme", bucket = "objects" } }
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

/// The native component that serves objects, `schema::native::OBJECT`.
const OBJECT: Name = Name::from_static(schema::native::OBJECT);

/// A container a test grants: a topic of the log.
const FILES: TopicName = TopicName::from_static("test:files@1");

/// How often an `object` host brings its store to what the log names: `object`'s `COLLECT`.
const COLLECT: Duration = Duration::from_hours(1);

/// How long content no event names is kept: `object`'s `HELD`, a day.
const HELD: Duration = Duration::from_hours(24);

/// Starts the canonical locket with no component of the release: `object` is native.
async fn objects() -> Sim {
    Sim::builder(LOCKET).release(&[]).start().await
}

#[tokio::test(start_paused = true)]
async fn a_range_read_returns_the_bytes_inclusive() {
    let sim = objects().await;
    let content = stream::iter([Ok(Bytes::from_static(b"0123456789"))]).boxed();
    let written = Message {
        value: Write,
        streams: vec![content],
    };
    let (hash, _) = sim
        .request::<Write>(&OBJECT, Some(&CLOUD), written)
        .await
        .expect("kept")
        .value;
    for (start, end, bytes) in [(3, 5, &b"345"[..]), (7, 99, b"789")] {
        let read = Read {
            hash: hash.clone(),
            start,
            end,
        };
        let mut read = sim
            .request::<Read>(&OBJECT, Some(&CLOUD), read)
            .await
            .expect("held");
        let content = read.streams.pop().expect("the content");
        let chunks: Vec<Bytes> = content.try_collect().await.expect("read whole");
        assert_eq!(chunks.concat(), bytes);
    }
}

#[tokio::test(start_paused = true)]
async fn a_host_not_of_the_role_object_refuses_object_requests() {
    let sim = objects().await;
    let read = Read {
        hash: schema::object::Hash::of(b"").to_string(),
        start: 0,
        end: 0,
    };
    let refused = sim.request::<Read>(&OBJECT, Some(&GUEST), read).await;
    assert_matches!(refused, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn named_content_is_kept_past_a_day() {
    let sim = objects().await;
    sim.declare(|declaration| {
        let object = declaration.components.get_mut(&OBJECT).expect("object");
        object.grants.containers.insert(FILES, Mode::Read);
    })
    .await;
    let content = stream::iter([Ok(Bytes::from_static(b"named"))]).boxed();
    let written = Message {
        value: Write,
        streams: vec![content],
    };
    let (hash, size) = sim
        .request::<Write>(&OBJECT, Some(&CLOUD), written)
        .await
        .expect("kept")
        .value;
    let object = Object {
        hash: hash.parse().expect("a hash"),
        size,
    };
    let name = Put {
        topic: FILES,
        key: "named".to_owned(),
        value: Some(schema::encode(&object)),
        when: None,
    };
    sim.log_as(&Principal::Operator)
        .append(vec![name])
        .await
        .expect("named");
    tokio::time::sleep(HELD + COLLECT).await;
    let read = Read {
        hash,
        start: 0,
        end: size,
    };
    assert_matches!(
        sim.request::<Read>(&OBJECT, Some(&CLOUD), read).await,
        Ok(_)
    );
}

#[tokio::test(start_paused = true)]
#[ignore = "object ages content by the operating system's clock and file times, not the kernel's clock"]
async fn unnamed_content_is_deleted_after_a_day() {
    let sim = objects().await;
    let content = stream::iter([Ok(Bytes::from_static(b"unnamed"))]).boxed();
    let written = Message {
        value: Write,
        streams: vec![content],
    };
    let (hash, size) = sim
        .request::<Write>(&OBJECT, Some(&CLOUD), written)
        .await
        .expect("kept")
        .value;
    tokio::time::sleep(HELD + COLLECT).await;
    let read = Read {
        hash,
        start: 0,
        end: size,
    };
    assert_matches!(
        sim.request::<Read>(&OBJECT, Some(&CLOUD), read).await,
        Err(schema::Error::Retry(_))
    );
}

#[tokio::test(start_paused = true)]
async fn an_object_host_fetches_named_content_it_lacks() {
    for seed in seeds() {
        let sim = Sim::builder(OBJECTS).seed(seed).release(&[]).start().await;
        sim.declare(|declaration| {
            let object = declaration.components.get_mut(&OBJECT).expect("object");
            object.grants.containers.insert(FILES, Mode::Read);
        })
        .await;
        sim.partition(&CLOUD, &GUEST);
        let content = stream::iter([Ok(Bytes::from_static(b"named"))]).boxed();
        let written = Message {
            value: Write,
            streams: vec![content],
        };
        let (hash, size) = sim
            .request::<Write>(&OBJECT, Some(&CLOUD), written)
            .await
            .expect("kept")
            .value;
        let object = Object {
            hash: hash.parse().expect("a hash"),
            size,
        };
        let name = Put {
            topic: FILES,
            key: "named".to_owned(),
            value: Some(schema::encode(&object)),
            when: None,
        };
        sim.log_as(&Principal::Operator)
            .append(vec![name])
            .await
            .expect("named");
        sim.heal(&CLOUD, &GUEST);
        tokio::time::sleep(COLLECT + Duration::from_secs(60)).await;
        let read = Read {
            hash,
            start: 0,
            end: size,
        };
        assert_matches!(
            sim.request::<Read>(&OBJECT, Some(&GUEST), read).await,
            Ok(_)
        );
    }
}

#[ignore = "object's bucket client sends to Cloud Storage itself, not through the kernel's sender"]
#[tokio::test(start_paused = true)]
async fn an_object_hosts_bucket_holds_its_content() {
    let sim = Sim::builder(BUCKETED).undeclared().start().await;
    assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Converged));
    let content = stream::iter([Ok(Bytes::from_static(b"bucketed"))]).boxed();
    let written = Message {
        value: Write,
        streams: vec![content],
    };
    let (hash, _) = sim
        .request::<Write>(&OBJECT, Some(&CLOUD), written)
        .await
        .expect("kept")
        .value;
    let name = format!("blake3/{hash}");
    let held = sim.until(async || {
        let google = sim.google();
        let mut held = google.objects.iter();
        let found = held.find(|((_, object), _)| *object == name);
        found.map(|(_, content)| content.clone())
    });
    assert_eq!(held.await, b"bucketed");
}
