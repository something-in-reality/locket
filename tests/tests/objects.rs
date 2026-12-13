//! Objects: content stored by its hash on the hosts with the role `object`, named by an event in
//! its container, read in ranges, and kept while the log references it.

use std::assert_matches;
use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use kernel::Message;
use manifest::{Locket, Role};
use object_store::ObjectStoreExt as _;
use schema::declaration::{Mode, Platform};
use schema::object::{Hash, Object, Read, Write};
use schema::test::{CLOUD, GUEST};
use schema::{Hostname, Name, Placement, Principal, TopicName};
use serde_json::json;
use tests::guests::locket::blobstore::types::ObjectId;
use tests::guests::test::probe::probe::{
    CopyObject, DeleteObject, MoveObject, ReadObject, WriteObject,
};
use tests::{Exit, Sim, Verb, app, each_seed, host, locket};

/// Returns a locket of two hosts with the role `object`: `cloud`, which stores the log, and
/// `guest`, which builds.
fn objects() -> Locket {
    Locket {
        hosts: BTreeMap::from([
            (
                GUEST,
                host(Platform::Aarch64Linux, [Role::Builder, Role::Object]),
            ),
            (
                CLOUD,
                host(Platform::Aarch64Linux, [Role::Log, Role::Object]),
            ),
        ]),
        apps: BTreeMap::new(),
        ..locket()
    }
}

/// Returns a locket of one host, `cloud`, which builds and has the roles `log` and `object`.
fn alone() -> Locket {
    let cloud = host(
        Platform::Aarch64Linux,
        [Role::Builder, Role::Log, Role::Object],
    );
    Locket {
        hosts: BTreeMap::from([(CLOUD, cloud)]),
        apps: BTreeMap::new(),
        ..locket()
    }
}

/// Returns the canonical locket in which `cloud` stores its objects in the bucket `objects` of
/// the account `acme` in the Google Cloud stand-in, and the relay issues the tokens for `object`.
fn bucketed() -> Locket {
    let mut locket = locket();
    locket.relay = Some(Hostname::from_static("relay.example.org"));
    let cloud = locket.hosts.get_mut(&CLOUD).expect("cloud");
    let objects = json!({ "google-cloud": { "account": "acme", "bucket": "objects" } });
    cloud.objects = Some(serde_json::from_value(objects).expect("a bucket"));
    locket
}

/// The file of [`bucketed`]'s account `acme`: the project creates the buckets for hosts'
/// services in `australia-southeast1`.
const BUCKETS: &str = "[buckets]\nlocation = \"australia-southeast1\"\n";

/// The native component that serves objects, `schema::native::OBJECT`.
const OBJECT: Name = Name::from_static(schema::native::OBJECT);

/// The container the probe is granted, which is a topic of the log.
const FILES: TopicName = TopicName::from_static("test:files@1");

/// A container no component is granted.
const OTHER: TopicName = TopicName::from_static("test:other@1");

/// An object's content.
const OLD: &[u8] = b"content";

/// Different content with the same length as [`OLD`].
const NEW: &[u8] = b"changed";

/// How often an `object` host reconciles its store with the objects the log references:
/// `object`'s `COLLECT`.
const COLLECT: Duration = Duration::from_hours(1);

/// Starts `locket` with the app `probe` on `host`, which declares the container [`FILES`] and is
/// granted it as `mode`. Returns the simulation and the probe.
async fn probed(mut locket: Locket, host: Name, mode: Mode) -> (Sim, Placement) {
    let mode = match mode {
        Mode::Read => "read",
        Mode::Write => "write",
    };
    let probe = app([host.clone()], []);
    locket.apps.insert(Name::from_static("probe"), probe);
    let component = format!(
        "memory = \"64 MiB\"\n\n[grants]\ncontainers = {{ \"{FILES}\" = \"{mode}\" }}\n\n\
         [topics.\"{FILES}\"]\nretention = \"forever\"\n"
    );
    let sim = Sim::builder(locket)
        .app("github:test/probe", "probe", &component)
        .start()
        .await;
    let probe = Placement {
        component: Name::from_static("probe"),
        host,
    };
    (sim, probe)
}

/// Returns `object` on `host`.
fn object(host: Name) -> Placement {
    Placement {
        component: OBJECT,
        host,
    }
}

/// Returns whether `host`'s object store contains the content of `hash`, looked up by the
/// store's key for it.
async fn stored(sim: &Sim, host: &Name, hash: &Hash) -> bool {
    let key = object_store::path::Path::from(schema::object::key(hash));
    sim.host(host).objects().head(&key).await.is_ok()
}

/// Returns the id of the object `name` in [`FILES`].
fn id(name: &str) -> ObjectId {
    ObjectId {
        container: FILES.to_string(),
        object: name.to_owned(),
    }
}

/// Returns the probe's request to write `content` as the object `name` in [`FILES`], marked
/// finished.
fn write(name: &str, content: &[u8]) -> WriteObject {
    WriteObject {
        id: id(name),
        content: content.to_vec(),
        finished: true,
    }
}

/// Returns the probe's request to read the whole object `name` in [`FILES`].
fn read(name: &str) -> ReadObject {
    ReadObject {
        id: id(name),
        start: 0,
        end: u64::MAX,
        replacement: None,
    }
}

#[test]
fn an_object_is_an_event_naming_its_hash_and_size() {
    each_seed(async || {
        let (sim, probe) = probed(alone(), CLOUD, Mode::Write).await;
        let written = sim.operator().call(&probe, write("a", OLD)).await;
        assert_eq!(written, Ok(Ok(())));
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
    });
}

#[test]
fn a_range_read_returns_the_bytes_inclusive() {
    each_seed(async || {
        let (sim, probe) = probed(alone(), CLOUD, Mode::Write).await;
        let operator = sim.operator();
        let written = operator.call(&probe, write("a", b"0123456789")).await;
        assert_eq!(written, Ok(Ok(())));
        for (start, end, bytes) in [(3, 5, &b"345"[..]), (7, 99, b"789")] {
            let range = ReadObject {
                start,
                end,
                ..read("a")
            };
            assert_eq!(operator.call(&probe, range).await, Ok(Ok(bytes.to_vec())));
        }
    });
}

#[test]
fn content_is_verified_against_its_hash_as_it_is_read() {
    each_seed(async || {
        let (sim, probe) = probed(alone(), CLOUD, Mode::Write).await;
        let operator = sim.operator();
        assert_eq!(operator.call(&probe, write("a", OLD)).await, Ok(Ok(())));
        let hash = Hash::of(OLD);
        assert!(stored(&sim, &CLOUD, &hash).await);
        let key = object_store::path::Path::from(schema::object::key(&hash));
        let corrupted = sim
            .host(&CLOUD)
            .objects()
            .put(&key, NEW.to_vec().into())
            .await;
        corrupted.expect("the disk is written");
        assert_matches!(operator.call(&probe, read("a")).await, Ok(Err(_)));
    });
}

#[test]
fn a_host_not_of_the_role_object_keeps_nothing() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), GUEST, Mode::Write).await;
        let written = sim.operator().call(&probe, write("a", OLD)).await;
        assert_eq!(written, Ok(Ok(())));
        let hash = Hash::of(OLD);
        let held = (
            stored(&sim, &CLOUD, &hash).await,
            stored(&sim, &GUEST, &hash).await,
        );
        assert_eq!(held, (true, false));
    });
}

#[test]
fn an_unfinished_write_leaves_the_object_as_it_was() {
    each_seed(async || {
        let (sim, probe) = probed(alone(), CLOUD, Mode::Write).await;
        let operator = sim.operator();
        assert_eq!(operator.call(&probe, write("a", OLD)).await, Ok(Ok(())));
        let unfinished = WriteObject {
            finished: false,
            ..write("a", NEW)
        };
        assert_matches!(operator.call(&probe, unfinished).await, Ok(Err(_)));
        assert_eq!(operator.call(&probe, read("a")).await, Ok(Ok(OLD.to_vec())));
    });
}

#[test]
fn a_read_carries_the_object_as_it_was_when_opened() {
    each_seed(async || {
        let (sim, probe) = probed(alone(), CLOUD, Mode::Write).await;
        let operator = sim.operator();
        assert_eq!(operator.call(&probe, write("a", OLD)).await, Ok(Ok(())));
        let replaced = ReadObject {
            replacement: Some(NEW.to_vec()),
            ..read("a")
        };
        assert_eq!(operator.call(&probe, replaced).await, Ok(Ok(OLD.to_vec())));
        assert_eq!(operator.call(&probe, read("a")).await, Ok(Ok(NEW.to_vec())));
    });
}

#[test]
fn an_object_host_fetches_named_content_it_lacks() {
    each_seed(async || {
        let (sim, probe) = probed(objects(), CLOUD, Mode::Write).await;
        sim.partition(&CLOUD, &GUEST);
        let written = sim.operator().call(&probe, write("a", OLD)).await;
        assert_eq!(written, Ok(Ok(())));
        sim.heal(&CLOUD, &GUEST);
        tokio::time::sleep(COLLECT + Duration::from_secs(60)).await;
        let hash = Hash::of(OLD);
        let held = (
            stored(&sim, &CLOUD, &hash).await,
            stored(&sim, &GUEST, &hash).await,
        );
        assert_eq!(held, (true, true));
    });
}

#[test]
fn content_an_older_held_event_names_is_kept() {
    each_seed(async || {
        let (sim, probe) = probed(objects(), CLOUD, Mode::Write).await;
        let operator = sim.operator();
        sim.partition(&CLOUD, &GUEST);
        assert_eq!(operator.call(&probe, write("a", OLD)).await, Ok(Ok(())));
        assert_eq!(operator.call(&probe, write("a", NEW)).await, Ok(Ok(())));
        sim.heal(&CLOUD, &GUEST);
        tokio::time::sleep(COLLECT + Duration::from_secs(60)).await;
        assert!(stored(&sim, &GUEST, &Hash::of(OLD)).await);
    });
}

#[test]
fn copy_move_and_delete_move_no_bytes() {
    each_seed(async || {
        let (sim, probe) = probed(alone(), CLOUD, Mode::Write).await;
        let operator = sim.operator();
        assert_eq!(operator.call(&probe, write("a", OLD)).await, Ok(Ok(())));
        let copy = CopyObject {
            source: id("a"),
            destination: id("b"),
        };
        let moved = MoveObject {
            source: id("b"),
            destination: id("c"),
        };
        assert_eq!(operator.call(&probe, copy).await, Ok(Ok(())));
        assert_eq!(operator.call(&probe, moved).await, Ok(Ok(())));
        let deleted = operator.call(&probe, DeleteObject { id: id("c") }).await;
        assert_eq!(deleted, Ok(Ok(())));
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
    });
}

#[test]
fn a_container_is_reached_only_as_granted() {
    each_seed(async || {
        let (sim, probe) = probed(alone(), CLOUD, Mode::Read).await;
        let operator = sim.operator();
        assert_matches!(operator.call(&probe, write("a", OLD)).await, Ok(Err(_)));
        let ungranted = ReadObject {
            id: ObjectId {
                container: OTHER.to_string(),
                object: "a".to_owned(),
            },
            ..read("a")
        };
        assert_matches!(operator.call(&probe, ungranted).await, Ok(Err(_)));
        assert_eq!(sim.records(&FILES).await, Vec::new());
    });
}

#[test]
fn a_host_not_of_the_role_object_refuses_object_requests() {
    each_seed(async || {
        let (sim, _) = probed(locket(), CLOUD, Mode::Read).await;
        let read = Read {
            hash: Hash::of(b"").to_string(),
            start: 0,
            end: 0,
        };
        let refused = sim.operator().request::<Read>(&object(GUEST), read).await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
    });
}

#[test]
fn an_object_hosts_bucket_holds_its_content() {
    each_seed(async || {
        let sim = Sim::builder(bucketed())
            .write("accounts/google-cloud/acme.toml", BUCKETS)
            .undeclared()
            .start()
            .await;
        let deployed = sim
            .run(Verb::Deploy {
                locket: None,
                yes: true,
            })
            .await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let content = stream::iter([Ok(Bytes::from_static(b"bucketed"))]).boxed();
        let written = Message {
            value: Write,
            streams: vec![content],
        };
        let kept = sim
            .operator()
            .request::<Write>(&object(CLOUD), written)
            .await;
        let (hash, _) = kept.expect("kept").value;
        let name = format!("blake3/{hash}");
        let held = sim.until(async || {
            let google = sim.google();
            let mut held = google.objects.iter();
            let found = held.find(|((_, object), _)| *object == name);
            found.map(|(_, content)| content.clone())
        });
        assert_eq!(held.await, b"bucketed");
    });
}
