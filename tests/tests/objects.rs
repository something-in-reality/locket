//! Objects: content kept by its hash on the hosts of the role `object`, named by an event of its
//! container, read in ranges, and kept while the log names it.

use std::assert_matches;
use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use kernel::Message;
use locket_test::guests::locket::blobstore::types::ObjectId;
use locket_test::guests::test::probe::probe::{
    CopyObject, DeleteObject, MoveObject, ReadObject, WriteObject,
};
use locket_test::{Consent, Exit, LOCKET, Sim, seeds};
use schema::declaration::{Component, Grants, Mode};
use schema::object::{Hash, Object, Read, Write};
use schema::test::{CLOUD, GUEST};
use schema::{Name, Placement, Principal, Retention, TopicName};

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

/// A locket of one host, `cloud`, which builds and is of the roles `log` and `object`.
const ALONE: &str = r#"
[locket]
name = "test"

[hosts.cloud]
platform = "aarch64-linux"
roles = ["builder", "log", "object"]
modules = ["base"]
users = []
"#;

/// The canonical locket whose `cloud` keeps its objects in the bucket `objects` of the stand-in
/// Google Cloud's account `acme`, and whose relay issues `object`'s tokens.
const BUCKETED: &str = r#"
[locket]
name = "test"
relay = "relay.example.org"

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

/// [`BUCKETED`]'s account `acme`: the project makes the buckets of hosts' services in
/// `australia-southeast1`.
const BUCKETS: &str = "[buckets]\nlocation = \"australia-southeast1\"\n";

/// The native component that serves objects, `schema::native::OBJECT`.
const OBJECT: Name = Name::from_static(schema::native::OBJECT);

/// The container the probe is granted: a topic of the log.
const FILES: TopicName = TopicName::from_static("test:files@1");

/// A container no component is granted.
const OTHER: TopicName = TopicName::from_static("test:other@1");

/// An object's content.
const OLD: &[u8] = b"content";

/// Another content, of [`OLD`]'s length.
const NEW: &[u8] = b"changed";

/// How often an `object` host brings its store to what the log names: `object`'s `COLLECT`.
const COLLECT: Duration = Duration::from_hours(1);

/// How long content no event names is kept: `object`'s `HELD`, seven days.
const HELD: Duration = Duration::from_hours(7 * 24);

/// Starts the locket `locket` states with no component of the release, `object` being native,
/// and places the guest `probe` on `host`, granted the container [`FILES`] as `mode`.
async fn probed(locket: &str, host: Name, mode: Mode) -> (Sim, Placement) {
    let sim = Sim::builder(locket).release(&[]).start().await;
    let grants = Grants {
        containers: BTreeMap::from([(FILES, mode)]),
        ..Grants::default()
    };
    let probe = sim
        .place(
            "probe",
            Component {
                grants,
                ..sim.guest("probe", &[host])
            },
        )
        .await;
    (sim, probe)
}

/// Returns the id of the object `name` of [`FILES`].
fn id(name: &str) -> ObjectId {
    ObjectId {
        container: FILES.to_string(),
        object: name.to_owned(),
    }
}

/// Returns the probe's request to write `content` as the object `name` of [`FILES`], finished.
fn write(name: &str, content: &[u8]) -> WriteObject {
    WriteObject {
        id: id(name),
        content: content.to_vec(),
        finished: true,
    }
}

/// Returns the probe's request to read the object `name` of [`FILES`] whole.
fn read(name: &str) -> ReadObject {
    ReadObject {
        id: id(name),
        start: 0,
        end: u64::MAX,
        replacement: None,
    }
}

#[tokio::test(start_paused = true)]
async fn an_object_is_an_event_naming_its_hash_and_size() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Write).await;
    assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
    let object = Object {
        hash: Hash::of(OLD),
        size: u64::try_from(OLD.len()).expect("small"),
    };
    let records = sim.records(&FILES).await.into_iter();
    let records: Vec<_> = records
        .map(|record| (record.key, record.author, record.value))
        .collect();
    let named = (
        "a".to_owned(),
        Principal::Component(probe),
        Some(schema::encode(&object)),
    );
    assert_eq!(records, [named]);
}

#[tokio::test(start_paused = true)]
async fn a_range_read_returns_the_bytes_inclusive() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Write).await;
    assert_eq!(
        sim.call(&probe, write("a", b"0123456789")).await,
        Ok(Ok(()))
    );
    for (start, end, bytes) in [(3, 5, &b"345"[..]), (7, 99, b"789")] {
        let range = ReadObject {
            start,
            end,
            ..read("a")
        };
        assert_eq!(sim.call(&probe, range).await, Ok(Ok(bytes.to_vec())));
    }
}

#[tokio::test(start_paused = true)]
async fn content_is_verified_against_its_hash_as_it_is_read() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Write).await;
    assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
    sim.corrupt(&CLOUD, &Hash::of(OLD), NEW).await;
    assert_matches!(sim.call(&probe, read("a")).await, Ok(Err(_)));
}

#[tokio::test(start_paused = true)]
async fn a_host_not_of_the_role_object_keeps_nothing() {
    let (sim, probe) = probed(LOCKET, GUEST, Mode::Write).await;
    assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
    let hash = Hash::of(OLD);
    assert_eq!(
        (
            sim.stored(&CLOUD, &hash).await,
            sim.stored(&GUEST, &hash).await
        ),
        (true, false)
    );
}

#[tokio::test(start_paused = true)]
async fn an_unfinished_write_leaves_the_object_as_it_was() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Write).await;
    assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
    let unfinished = WriteObject {
        finished: false,
        ..write("a", NEW)
    };
    assert_matches!(sim.call(&probe, unfinished).await, Ok(Err(_)));
    assert_eq!(sim.call(&probe, read("a")).await, Ok(Ok(OLD.to_vec())));
}

#[tokio::test(start_paused = true)]
async fn a_read_carries_the_object_as_it_was_when_opened() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Write).await;
    assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
    let replaced = ReadObject {
        replacement: Some(NEW.to_vec()),
        ..read("a")
    };
    assert_eq!(sim.call(&probe, replaced).await, Ok(Ok(OLD.to_vec())));
    assert_eq!(sim.call(&probe, read("a")).await, Ok(Ok(NEW.to_vec())));
}

#[tokio::test(start_paused = true)]
async fn an_object_host_fetches_named_content_it_lacks() {
    for seed in seeds() {
        let sim = Sim::builder(OBJECTS).seed(seed).release(&[]).start().await;
        let grants = Grants {
            containers: BTreeMap::from([(FILES, Mode::Write)]),
            ..Grants::default()
        };
        let probe = sim
            .place(
                "probe",
                Component {
                    grants,
                    ..sim.guest("probe", &[CLOUD])
                },
            )
            .await;
        sim.partition(&CLOUD, &GUEST);
        assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
        sim.heal(&CLOUD, &GUEST);
        tokio::time::sleep(COLLECT + Duration::from_secs(60)).await;
        let hash = Hash::of(OLD);
        assert_eq!(
            (
                sim.stored(&CLOUD, &hash).await,
                sim.stored(&GUEST, &hash).await
            ),
            (true, true)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn content_no_held_event_names_is_deleted_after_seven_days() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Write).await;
    sim.declare(|declaration| {
        declaration.topics.insert(FILES, Retention::Compact);
    })
    .await;
    assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
    assert_eq!(
        sim.call(&probe, DeleteObject { id: id("a") }).await,
        Ok(Ok(()))
    );
    tokio::time::sleep(HELD + COLLECT).await;
    assert!(!sim.stored(&CLOUD, &Hash::of(OLD)).await);
}

#[tokio::test(start_paused = true)]
async fn named_content_is_kept_past_seven_days() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Write).await;
    assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
    tokio::time::sleep(HELD + COLLECT).await;
    assert!(sim.stored(&CLOUD, &Hash::of(OLD)).await);
}

#[tokio::test(start_paused = true)]
async fn content_an_older_held_event_names_is_kept() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Write).await;
    assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
    assert_eq!(sim.call(&probe, write("a", NEW)).await, Ok(Ok(())));
    tokio::time::sleep(HELD + COLLECT).await;
    assert!(sim.stored(&CLOUD, &Hash::of(OLD)).await);
}

#[tokio::test(start_paused = true)]
async fn copy_move_and_delete_move_no_bytes() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Write).await;
    assert_eq!(sim.call(&probe, write("a", OLD)).await, Ok(Ok(())));
    let copy = CopyObject {
        source: id("a"),
        destination: id("b"),
    };
    let moved = MoveObject {
        source: id("b"),
        destination: id("c"),
    };
    assert_eq!(sim.call(&probe, copy).await, Ok(Ok(())));
    assert_eq!(sim.call(&probe, moved).await, Ok(Ok(())));
    assert_eq!(
        sim.call(&probe, DeleteObject { id: id("c") }).await,
        Ok(Ok(()))
    );
    let object = Object {
        hash: Hash::of(OLD),
        size: u64::try_from(OLD.len()).expect("small"),
    };
    let named = Some(schema::encode(&object));
    let records = sim.records(&FILES).await.into_iter();
    let records: Vec<_> = records.map(|record| (record.key, record.value)).collect();
    let events = [
        ("a", &named),
        ("b", &named),
        ("b", &None),
        ("c", &named),
        ("c", &None),
    ];
    let events = events.map(|(key, value)| (key.to_owned(), value.clone()));
    assert_eq!(records, events);
}

#[tokio::test(start_paused = true)]
async fn a_container_is_reached_only_as_granted() {
    let (sim, probe) = probed(ALONE, CLOUD, Mode::Read).await;
    assert_matches!(sim.call(&probe, write("a", OLD)).await, Ok(Err(_)));
    let ungranted = ReadObject {
        id: ObjectId {
            container: OTHER.to_string(),
            object: "a".to_owned(),
        },
        ..read("a")
    };
    assert_matches!(sim.call(&probe, ungranted).await, Ok(Err(_)));
    assert_eq!(sim.records(&FILES).await, Vec::new());
}

#[tokio::test(start_paused = true)]
async fn a_host_not_of_the_role_object_refuses_object_requests() {
    let (sim, _) = probed(LOCKET, CLOUD, Mode::Read).await;
    let read = Read {
        hash: Hash::of(b"").to_string(),
        start: 0,
        end: 0,
    };
    let refused = sim.request::<Read>(&OBJECT, Some(&GUEST), read).await;
    assert_matches!(refused, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn an_object_hosts_bucket_holds_its_content() {
    let sim = Sim::builder(BUCKETED)
        .write("accounts/google-cloud/acme.toml", BUCKETS)
        .undeclared()
        .start()
        .await;
    let deployed = sim.deploy(Consent::Yes).await;
    assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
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
