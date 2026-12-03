//! The app template's component in the host's runtime: handed records of its topic `notes`,
//! streaming blobs, appending to its topic `shouted`, and answering its page.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;

use app::{App, Apps, Caller, Context, Entry, Error, Handled, Output};
use http_body_util::{BodyExt as _, Empty};
use iroh::endpoint::presets;
use iroh::{Endpoint, RelayMode};
use iroh_blobs::Hash;
use log::{Offset, Record};

/// The template's component, as the flake built it.
const COMPONENT: &str = env!("LOCKET_TEMPLATE_COMPONENT");

/// The topic the template is handed: its own `notes`.
const NOTES: &str = "app-template/notes";

/// A host running the template as app `app-template`: its blob store.
struct Host {
    app: App,
    store: object::Store,
    endpoint: Endpoint,
}

impl Host {
    /// Returns a host whose instances' memory is `memory` bytes.
    async fn new(memory: usize) -> Host {
        let apps = Apps::with_memory(memory).expect("the engine");
        let app = apps.load(
            "app-template".parse().expect("a name"),
            Path::new(COMPONENT),
        );
        let endpoint = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind()
            .await
            .expect("an endpoint");
        Host {
            app: app.expect("the template loads"),
            store: object::Store::memory(&endpoint),
            endpoint,
        }
    }

    /// Hands the record of `key` holding `value`, WAVE text, and naming `blobs`.
    async fn hand(&self, key: &str, value: Option<&str>, blobs: Vec<Hash>) -> app::Result<Handled> {
        let record = Record {
            offset: Offset::from(1),
            time: jiff::Timestamp::UNIX_EPOCH,
            author: self.endpoint.id(),
            payload: Entry {
                key: key.as_bytes().to_vec(),
                value: value.map(str::to_owned),
                blobs,
            },
        };
        let context = Context {
            store: self.store.clone(),
            providers: Vec::new(),
        };
        self.app.handle_record(NOTES, &record, context).await
    }
}

/// Returns the records `handled` appended, which is done.
fn outputs(handled: app::Result<Handled>) -> Vec<Output> {
    match handled.expect("the template handles a record") {
        Handled::Done { outputs, .. } => outputs,
        other => panic!("not done: {other:?}"),
    }
}

// The template's input is its own topic `notes`, read from the topic it exports.
#[tokio::test]
async fn reads_its_inputs_from_its_exports() {
    let host = Host::new(app::MEMORY).await;
    let inputs: Vec<&str> = host.app.inputs().collect();
    assert_eq!(inputs, [NOTES]);
}

// A note is appended to `shouted` with its text upper-cased, as the WAVE text of the template's
// `shout`; a note deleting its key deletes the key in `shouted`.
#[tokio::test]
async fn appends_each_note_shouted() {
    let host = Host::new(app::MEMORY).await;
    let shouted = outputs(
        host.hand("page", Some(r#"{text: "a page"}"#), Vec::new())
            .await,
    );
    assert_eq!(shouted.len(), 1);
    assert_eq!(shouted[0].name, "shouted");
    assert_eq!(shouted[0].entry.key, b"page");
    assert_eq!(
        shouted[0].entry.value.as_deref(),
        Some(r#"{text: "A PAGE"}"#)
    );
    let deleted = outputs(host.hand("page", None, Vec::new()).await);
    assert_eq!(deleted[0].entry.value, None);
}

// A record whose value is no `note` is refused before the app is handed it.
#[tokio::test]
async fn refuses_a_value_of_another_type() {
    let host = Host::new(app::MEMORY).await;
    let refused = host.hand("page", Some(r#""a page""#), Vec::new()).await;
    assert!(matches!(refused, Err(Error::Invalid { .. })), "{refused:?}");
    let refused = host
        .hand("page", Some(r#"{title: "a page"}"#), Vec::new())
        .await;
    assert!(matches!(refused, Err(Error::Invalid { .. })), "{refused:?}");
}

// A blob four times the instance's memory is read and added as streams: the app's copy is the
// blob upper-cased, whole, and held by the store until the answer is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn streams_a_blob_larger_than_the_instance() {
    const MEMORY: usize = 4 * 1024 * 1024;
    let host = Host::new(MEMORY).await;
    let text: Vec<u8> = b"a page, "
        .iter()
        .copied()
        .cycle()
        .take(4 * MEMORY)
        .collect();
    let blob = host.store.add_bytes(text.clone()).temp_tag().await;
    let blob = blob.expect("the blob is added");
    let handled = host
        .hand("page", Some(r#"{text: "a"}"#), vec![blob.hash()])
        .await;
    let Handled::Done { outputs, added } = handled.expect("an answer") else {
        panic!("not done");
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
    let host = Host::new(app::MEMORY).await;
    let absent = Hash::new(b"a blob no host holds");
    let handled = host
        .hand("page", Some(r#"{text: "a"}"#), vec![absent])
        .await;
    assert!(matches!(&handled, Ok(Handled::Retry(_))), "{handled:?}");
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
