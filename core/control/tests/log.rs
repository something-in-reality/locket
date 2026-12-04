//! A log's server deciding by an `Admission`, in process: its endpoint admits by the admission,
//! open to units on the log, and its server authorizes each append and read by it, every endpoint
//! on loopback.

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use control::admission::{self, Admission, Handshake};
use control::{Declaration, Grant, Prefix, Roles, Status, Topology, Unit};
use identity::{Host, Locket, Name, Root, SecretKey, Seed};
use log::server::Server;
use log::{Batch, Entry, Log, Topic};
use net::{Endpoint, Loopback};
use nix::StorePath;
use tokio::sync::watch;

/// The longest a client waits for the log.
const BOUND: Duration = Duration::from_secs(2);

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

fn topic(text: &str) -> Topic {
    text.parse().expect("a topic")
}

/// Binds an endpoint under `key` on `network`, admitting as a host's endpoint open to units on the
/// log by `admission`.
async fn endpoint(
    network: &Loopback,
    key: SecretKey,
    admission: &watch::Receiver<Admission>,
) -> Endpoint {
    let builder = net::Builder::new(key, None)
        .loopback(network)
        .admit(admission::host(admission.clone(), [log::ALPN]));
    builder.bind().await.expect("an endpoint")
}

/// Returns an entry of `key` on `topic`, in a batch.
fn entry(topic: Topic, key: &str) -> Batch {
    let entry = Entry {
        key: key.to_owned(),
        value: Some(Bytes::from_static(b"value")),
    };
    let mut batch = Batch::new();
    batch.put_on(topic, &entry);
    batch
}

// The log admits its locket's host to its own topics, a unit to the topics it is granted, and an
// operator once its handshake presents the locket's signature; and it refuses the unit outside
// its grant, appending and reading, and a stranger at the connection, which the stranger's client
// learns at once.
#[tokio::test]
async fn the_log_admits_by_the_admission() {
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
    let (admission, admitted) = watch::channel(admission);

    let network = Loopback::default();
    let dir = tempfile::tempdir().expect("a directory");
    let host = endpoint(&network, server.endpoint_key(), &admitted).await;
    let store = Server::open(dir.path(), host.id(), admitted.clone()).expect("the store");
    tokio::spawn({
        let (store, host, id) = (store.clone(), host.clone(), server.id());
        async move { store.run(&host, [id]).await }
    });
    let router = host.router().accept(log::ALPN, store);
    let _router = router
        .accept(admission::ALPN, Handshake::new(admission))
        .spawn();
    let id = server.id();
    let client = async |key: SecretKey| {
        let endpoint = endpoint(&network, key, &admitted).await;
        Log::new(endpoint, [id]).timeout(Some(BOUND))
    };

    let dev = client(dev.endpoint_key()).await;
    let system = nix::test_utils::system(
        "/nix/store/11111111111111111111111111111111-nixos-system-dev-26.11"
            .parse::<StorePath>()
            .expect("a store path"),
    );
    let status = Status::new(system, Ok(()));
    dev.writer()
        .commit(Batch::new().put(&status))
        .await
        .expect("the host's status");

    let runner = client(runner.endpoint_key()).await;
    let notes = runner
        .table(topic("runner/site/notes"))
        .await
        .expect("the granted table");
    notes
        .set("page", Bytes::from_static(b"two"))
        .await
        .expect("a granted append");
    runner
        .table(topic("feed/items"))
        .await
        .expect("a granted read");
    for refused in ["feed/items", "status", "mail"] {
        let appended = runner.writer().commit(&entry(topic(refused), "page")).await;
        assert!(
            appended.as_ref().is_err_and(log::Error::is_refused),
            "{refused}: {appended:?}"
        );
    }
    for refused in ["mail/inbox", "status"] {
        let read = runner.table(topic(refused)).await;
        assert!(
            read.as_ref().is_err_and(log::Error::is_refused),
            "{refused}: {:?}",
            read.err()
        );
    }

    let operator = admission::operator(&locket, None).loopback(&network);
    let operator = Log::new(operator.bind().await.expect("an endpoint"), [id]).timeout(Some(BOUND));
    let declared = operator
        .writer()
        .commit(Batch::new().put(&declaration))
        .await;
    declared.expect("the operator's declaration");
    let read = operator
        .table(topic("runner/site/notes"))
        .await
        .expect("the operator's read");
    assert_eq!(read.get("page"), Some(Bytes::from_static(b"two")));

    let stranger = endpoint(&network, SecretKey::from_bytes(&[8; 32]), &admitted).await;
    let stranger = Log::new(stranger, [id]).timeout(Some(BOUND));
    let refused = |error: &log::Error| matches!(error, log::Error::Net(net::Error::Refused { .. }));
    let requests = async {
        let appended = stranger
            .writer()
            .commit(&entry(topic("runner"), "page"))
            .await;
        assert!(appended.as_ref().is_err_and(refused), "{appended:?}");
        let read = stranger.table(topic("runner/site/notes")).await;
        assert!(read.as_ref().is_err_and(refused), "{:?}", read.err());
    };
    tokio::time::timeout(Duration::from_secs(1), requests)
        .await
        .expect("both refused within a second");
}

// The first declaration: an operator appends it through a log whose admission has read none, and
// a host's own record is refused until a declaration names the host.
#[tokio::test]
async fn an_operator_appends_through_a_log_that_has_read_no_declaration() {
    let locket: Seed<Locket> = Seed::<Root>::generate().child(&name("home"));
    let (server, dev): (Seed<Host>, Seed<Host>) =
        (locket.child(&name("server")), locket.child(&name("dev")));
    let (admission, admitted) = watch::channel(Admission::new(locket.id()));

    let network = Loopback::default();
    let dir = tempfile::tempdir().expect("a directory");
    let host = endpoint(&network, server.endpoint_key(), &admitted).await;
    let store = Server::open(dir.path(), host.id(), admitted.clone()).expect("the store");
    tokio::spawn({
        let (store, host, id) = (store.clone(), host.clone(), server.id());
        async move { store.run(&host, [id]).await }
    });
    let router = host.router().accept(log::ALPN, store);
    let _router = router
        .accept(admission::ALPN, Handshake::new(admission))
        .spawn();
    let id = server.id();

    let dev = endpoint(&network, dev.endpoint_key(), &admitted).await;
    let dev = Log::new(dev, [id]).timeout(Some(BOUND));
    let system = nix::test_utils::system(
        "/nix/store/11111111111111111111111111111111-nixos-system-dev-26.11"
            .parse::<StorePath>()
            .expect("a store path"),
    );
    let status = dev
        .writer()
        .commit(Batch::new().put(&Status::new(system, Ok(()))))
        .await;
    assert!(
        status.as_ref().is_err_and(log::Error::is_refused),
        "{status:?}"
    );

    let roles = Roles::new(vec![name("server")]).expect("the roles");
    let hosts = BTreeMap::from([(name("server"), server.id())]);
    let topology = Topology::new(hosts, roles, Vec::new()).expect("a topology");
    let declaration = Declaration::new(topology, BTreeMap::new()).expect("a declaration");
    let operator = admission::operator(&locket, None).loopback(&network);
    let operator = Log::new(operator.bind().await.expect("an endpoint"), [id]).timeout(Some(BOUND));
    operator
        .writer()
        .commit(Batch::new().put(&declaration))
        .await
        .expect("the first declaration");
}
