//! The app template's component in the host's runtime: handed records, reading its state and
//! streaming blobs, and answering its page.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};

use app::{App, Apps, Caller, Context, Entry, Handled, Output, State};
use http_body_util::{BodyExt as _, Empty};
use iroh::endpoint::presets;
use iroh::{Endpoint, RelayMode};
use iroh_blobs::Hash;
use log::{Offset, Record};
use protocol::app::Changelog;

/// The template's component, as the flake built it.
const COMPONENT: &str = env!("LOCKET_TEMPLATE_COMPONENT");

/// The topic the tests hand records of.
const INPUT: &str = "input/records";

/// An app's topics folded, as a host holds them.
#[derive(Default)]
struct Changelogs(Mutex<BTreeMap<String, Changelog>>);

impl State for Changelogs {
    fn get(&self, topic: &str, key: &[u8]) -> Option<Record<Entry>> {
        let changelogs = self.0.lock().expect("the state is never poisoned");
        changelogs.get(topic)?.get(key).cloned()
    }
}

/// A host running the template as app `site`: its state, its blob store and the next offset,
/// each output committed at the next offsets after the record it answers.
struct Host {
    app: App,
    state: Arc<Changelogs>,
    store: object::Store,
    endpoint: Endpoint,
    next: u64,
}

impl Host {
    /// Returns a host whose instances' memory is `memory` bytes.
    async fn new(memory: usize) -> Host {
        let apps = Apps::with_memory(memory).expect("the engine");
        let app = apps.load("site".parse().expect("a name"), Path::new(COMPONENT));
        let endpoint = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind()
            .await
            .expect("an endpoint");
        Host {
            app: app.expect("the template loads"),
            state: Arc::default(),
            store: object::Store::memory(&endpoint),
            endpoint,
            next: 0,
        }
    }

    /// Hands the record of `key` holding `value` and naming `blobs`, and commits its outputs.
    async fn hand(&mut self, key: &str, value: Option<&str>, blobs: Vec<Hash>) -> Handled {
        let entry = Entry {
            key: key.as_bytes().to_vec(),
            value: value.map(|value| value.as_bytes().to_vec()),
            blobs,
        };
        let record = self.record(entry);
        let context = Context {
            state: self.state.clone(),
            store: self.store.clone(),
            providers: Vec::new(),
        };
        let handled = self.app.handle_record(INPUT, &record, context).await;
        let handled = handled.expect("the template handles a record");
        if let Handled::Done { outputs, .. } = &handled {
            for Output { name, entry } in outputs {
                let record = self.record(entry.clone());
                let mut changelogs = self.state.0.lock().expect("the state");
                let changelog = changelogs.entry(format!("site/{name}")).or_default();
                changelog.insert(record);
            }
        }
        handled
    }

    /// Returns the record of `entry` at the next offset, by this host.
    fn record(&mut self, entry: Entry) -> Record<Entry> {
        self.next += 1;
        Record {
            offset: Offset::from(self.next),
            time: jiff::Timestamp::UNIX_EPOCH,
            author: self.endpoint.id(),
            payload: entry,
        }
    }
}

/// Returns the outputs of `handled`, which is done.
fn outputs(handled: Handled) -> Vec<Output> {
    match handled {
        Handled::Done { outputs, .. } => outputs,
        other => panic!("not done: {other:?}"),
    }
}

// Each record of a key counts one more than the state holds: the app reads its own topic
// `seen`, which the host committed its earlier answers to. A record deleting its key is
// rejected.
#[tokio::test]
async fn counts_each_key_from_its_state() {
    let mut host = Host::new(app::MEMORY).await;
    for count in ["1", "2"] {
        let seen = outputs(host.hand("page", Some("a"), Vec::new()).await);
        assert_eq!(seen[0].name, "seen");
        assert_eq!(seen[0].entry.value.as_deref(), Some(count.as_bytes()));
    }
    let other = outputs(host.hand("logo", Some("b"), Vec::new()).await);
    assert_eq!(other[0].entry.value.as_deref(), Some(&b"1"[..]));
    let deleted = host.hand("page", None, Vec::new()).await;
    assert!(matches!(deleted, Handled::Reject(_)), "{deleted:?}");
}

// A blob four times the instance's memory is read and added as streams: the app's copy is the
// blob upper-cased, whole, and held by the store until the answer is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn streams_a_blob_larger_than_the_instance() {
    const MEMORY: usize = 4 * 1024 * 1024;
    let mut host = Host::new(MEMORY).await;
    let text: Vec<u8> = b"a page, "
        .iter()
        .copied()
        .cycle()
        .take(4 * MEMORY)
        .collect();
    let blob = host.store.add_bytes(text.clone()).temp_tag().await;
    let blob = blob.expect("the blob is added");
    let handled = host.hand("page", Some("a"), vec![blob.hash()]).await;
    let Handled::Done { outputs, added } = handled else {
        panic!("not done: {handled:?}");
    };
    let shouted = text.to_ascii_uppercase();
    assert_eq!(outputs[0].entry.blobs, [Hash::new(&shouted)]);
    assert_eq!(added.len(), 1);
    let copy = host.store.get_bytes(added[0].hash()).await;
    assert!(copy.expect("the copy is held") == shouted);
}

// A blob the record names that no host serves is answered `unavailable`, which the template
// answers by asking to be handed the record again.
#[tokio::test]
async fn unavailable_blob_is_retried() {
    let mut host = Host::new(app::MEMORY).await;
    let absent = Hash::new(b"a blob no host holds");
    let handled = host.hand("page", Some("a"), vec![absent]).await;
    assert!(
        matches!(&handled, Handled::Retry(why) if why.contains("Unavailable")),
        "{handled:?}"
    );
}

// The same component answers HTTP: its page at `/`.
#[tokio::test]
async fn answers_its_page() {
    let host = Host::new(app::MEMORY).await;
    let request = http::Request::get("/")
        .header(http::header::HOST, "localhost")
        .body(Empty::<bytes::Bytes>::new().map_err(|never| match never {}))
        .expect("a request");
    let caller = Caller::Client(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
    let page = host.app.handle(request, caller).await.expect("an answer");
    assert_eq!(page.status(), 200);
    let body = page
        .into_body()
        .collect()
        .await
        .expect("the body")
        .to_bytes();
    let page = std::str::from_utf8(&body).expect("utf-8");
    assert!(page.contains("<h1>app-template</h1>"), "{page}");
}
