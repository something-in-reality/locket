//! Units' clients in a locket in process: a table of a unit's prefix, read by a grant and refused
//! outside it; blobs tagged at the store host and fetched by another unit; a protocol a unit
//! accepts, reached by principals on what its grant serves alone; a unit removed by a newer
//! `Declaration`; and a unit no `Declaration` names.

use std::time::Duration;

use client::control::{Grant, Prefix};
use client::identity::{EndpointId, Format as _, SecretKey};
use client::log::{Batch, Entry, Topic};
use client::net::{Alpn, Endpoint};
use client::test_utils::Locket;
use client::{AcceptError, Bytes, Client, Connection, ProtocolHandler, blob, net};
use futures_util::StreamExt as _;

const ECHO: Alpn = Alpn::from_static("test/echo/1");
const OTHER: Alpn = Alpn::from_static("test/other/1");

/// The longest a test waits for the locket to reach a state.
const WAIT: Duration = Duration::from_secs(30);

/// Answers each stream with what it read.
#[derive(Debug, Clone)]
struct Echo;

impl ProtocolHandler for Echo {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let (mut send, mut recv) = connection.accept_bi().await?;
        let read = recv.read_to_end(64).await.map_err(AcceptError::from_err)?;
        send.write_all(&read).await.map_err(AcceptError::from_err)?;
        send.finish()?;
        connection.closed().await;
        Ok(())
    }
}

/// Sends `ping` to `peer` on `alpn` from `endpoint`, and returns the answer.
async fn echo(endpoint: &Endpoint, peer: EndpointId, alpn: &Alpn) -> Option<Vec<u8>> {
    let connection = endpoint.connect(peer, alpn).await.ok()?;
    let (mut send, mut recv) = connection.open_bi().await.ok()?;
    send.write_all(b"ping").await.ok()?;
    send.finish().ok()?;
    recv.read_to_end(64).await.ok()
}

/// A grant appending to `append`, reading `read`, and serving `serves`.
fn grant(append: &[&'static str], read: &[&'static str], serves: &[Alpn]) -> Grant {
    Grant {
        append: append
            .iter()
            .map(|text| Prefix::from_static(text))
            .collect(),
        read: read.iter().map(|text| Prefix::from_static(text)).collect(),
        serves: serves.to_vec(),
    }
}

fn topic(text: &str) -> Topic {
    text.parse().expect("a topic")
}

// A unit sets and gets a key in a table of its prefix, and is refused appending outside its grant
// and reading a prefix it is not granted; a second unit granted to read the prefix sees the
// entry, and is refused appending to it.
#[tokio::test]
async fn a_unit_keeps_its_table_and_a_granted_unit_reads_it() {
    let locket = Locket::new().await;
    let (site, site_credential) = locket.unit("site", grant(&["site"], &[], &[]));
    let (reader, reader_credential) = locket.unit("reader", grant(&[], &["site"], &[]));
    locket.declare([site, reader]).await;
    let connect = |credential| {
        Client::builder(credential)
            .loopback(locket.network())
            .connect()
    };
    let site = connect(site_credential).await.expect("the site's client");
    let reader = connect(reader_credential)
        .await
        .expect("the reader's client");

    let notes = site
        .log()
        .table(topic("site/notes"))
        .await
        .expect("its table");
    let offset = notes.set("page", Bytes::from_static(b"one")).await;
    let offset = offset.expect("the entry appended");
    assert_eq!(notes.get("page"), Some(Bytes::from_static(b"one")));
    assert_eq!(notes.keys(), ["page"]);

    let mut outside = Batch::new();
    let entry = Entry {
        key: "page".into(),
        value: None,
    };
    outside.put_on(topic("reader/notes"), &entry);
    let appended = site.log().writer().commit(&outside).await;
    assert!(appended.is_err_and(|error| error.is_refused()));
    let read = site.log().table(topic("elsewhere/notes")).await;
    assert!(read.is_err_and(|error| error.is_refused()));

    let read = reader.log().table(topic("site/notes")).await;
    let read = read.expect("the granted table");
    let first = tokio::time::timeout(WAIT, read.entries(None).next()).await;
    let first = first
        .expect("an entry in time")
        .expect("the topic's first entry");
    let expected = Entry {
        key: "page".into(),
        value: Some(Bytes::from_static(b"one")),
    };
    assert_eq!(first.expect("a readable entry"), (offset, expected));
    let set = read.set("page", Bytes::from_static(b"two")).await;
    assert!(set.is_err_and(|error| error.is_refused()));
}

// A unit names a blob it added by an entry of its prefix's topic with the segment `blobs`; the
// store host keeps it and fetches it from the unit's endpoint, and another unit fetches it by its
// hash from the topology's providers.
#[tokio::test]
async fn a_blob_a_unit_names_is_fetched_by_another() {
    let locket = Locket::new().await;
    let (site, site_credential) = locket.unit("site", grant(&["site"], &[], &[]));
    let (reader, reader_credential) = locket.unit("reader", Grant::default());
    locket.declare([site, reader]).await;
    let connect = |credential| {
        Client::builder(credential)
            .loopback(locket.network())
            .connect()
    };
    let site = connect(site_credential).await.expect("the site's client");
    let reader = connect(reader_credential)
        .await
        .expect("the reader's client");

    let added = site.blobs().add_bytes(b"a page".to_vec()).temp_tag().await;
    let added = added.expect("the blob added");
    let content = blob::Content::from(added.hash());
    let pages = site
        .log()
        .table("site/blobs/pages".parse().expect("a topic"));
    let pages = pages.await.expect("the container's table");
    let named = pages.set("index", content.encode().into()).await;
    named.expect("the entry naming the blob");
    site.blobs().keep_unnamed(added);
    let held = site.blobs().await_completion(content, locket.host().id());
    let held = tokio::time::timeout(WAIT, held).await;
    held.expect("held in time")
        .expect("the store host holds the blob");

    let providers = reader.topology().borrow().providers();
    let fetched = reader.blobs().fetch(content, providers).await;
    fetched.expect("the blob fetched from the store host");
    let read = reader.blobs().get_bytes(content.hash).await;
    assert_eq!(read.expect("the blob").as_ref(), b"a page");
}

// A protocol a unit accepts is reached by a host and by another unit on an ALPN the unit's grant
// serves, and by no stranger; one it accepts on an ALPN its grant does not serve is reached by
// none.
#[tokio::test]
async fn a_handler_is_reached_by_principals_on_a_served_alpn_alone() {
    let locket = Locket::new().await;
    let (site, site_credential) = locket.unit("site", grant(&[], &[], &[ECHO]));
    let (peer, peer_credential) = locket.unit("peer", Grant::default());
    locket.declare([site, peer]).await;
    let site = Client::builder(site_credential)
        .accept(ECHO, Echo)
        .accept(OTHER, Echo)
        .loopback(locket.network())
        .connect()
        .await
        .expect("the site's client");
    let peer = Client::builder(peer_credential).loopback(locket.network());
    let peer = peer.connect().await.expect("the peer's client");
    let stranger = net::Builder::new(SecretKey::generate(), None);
    let stranger = stranger.loopback(locket.network()).bind().await;
    let stranger = stranger.expect("the stranger's endpoint");

    let unit = EndpointId::from(site.id());
    let ping = Some(b"ping".to_vec());
    assert_eq!(echo(locket.host(), unit, &ECHO).await, ping);
    assert_eq!(echo(peer.endpoint(), unit, &ECHO).await, ping);
    assert_eq!(echo(&stranger, unit, &ECHO).await, None);
    assert_eq!(echo(locket.host(), unit, &OTHER).await, None);
}

// A unit a newer `Declaration` drops learns it, as its client closes, and the log refuses its
// next append; a unit still declared stays open.
#[tokio::test]
async fn a_removed_unit_is_refused_and_learns_it() {
    let locket = Locket::new().await;
    let (site, site_credential) = locket.unit("site", grant(&["site"], &[], &[]));
    let (kept, kept_credential) = locket.unit("kept", Grant::default());
    locket.declare([site, kept.clone()]).await;
    let connect = |credential| {
        Client::builder(credential)
            .loopback(locket.network())
            .connect()
    };
    let site = connect(site_credential).await.expect("the site's client");
    let kept_client = connect(kept_credential)
        .await
        .expect("the kept unit's client");
    let notes = site
        .log()
        .table(topic("site/notes"))
        .await
        .expect("its table");
    let set = notes.set("page", Bytes::from_static(b"one")).await;
    set.expect("the entry appended");

    locket.declare([kept]).await;
    let closed = tokio::time::timeout(WAIT, site.closed()).await;
    closed.expect("the removed unit learns it");
    let set = notes.set("page", Bytes::from_static(b"two")).await;
    assert!(set.is_err_and(|error| error.is_refused()));
    let open = tokio::time::timeout(Duration::from_millis(100), kept_client.closed()).await;
    assert!(open.is_err());
    assert_eq!(kept_client.topology().borrow().units().len(), 1);
}

// A unit no `Declaration` names is refused at the log's endpoint, which its client reports at
// once as undeclared.
#[tokio::test]
async fn an_undeclared_unit_learns_it_at_once() {
    let locket = Locket::new().await;
    let (site, _) = locket.unit("site", Grant::default());
    let (_, undeclared) = locket.unit("other", Grant::default());
    locket.declare([site]).await;
    let started = std::time::Instant::now();
    let connected = Client::builder(undeclared)
        .loopback(locket.network())
        .connect()
        .await;
    assert!(
        matches!(connected, Err(client::Error::Undeclared { .. })),
        "{:?}",
        connected.err()
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
}
