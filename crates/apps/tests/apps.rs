//! The component host over a log in process: two hosts, `server` and `dev`, each with its own
//! iroh endpoint on loopback, HTTP listener and components, serving the components built from
//! `apps/` that `BELMONT_APPS_COMPONENTS` holds: `status`, and the fixtures `topics` and
//! `filesystem`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::Path;

use apps::Apps;
use identity::{EndpointId, Host, Id, Name, SecretKey};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode};
use log::server::Server;
use log::{Access, Log, Payload};
use nix::{StorePath, System};
use object::Closure;
use protocol::{App, Declaration, Deploy, Newest, Roles, Status, Topology};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// The system each host is declared to run.
const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-server-26.11";

/// The system `edge` fails to switch to.
const EDGE_SYSTEM: &str = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-edge-26.11";

/// Returns the secret key of seed byte `seed`.
fn key(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

/// Returns `key`'s id as a host's.
fn id(key: &SecretKey) -> Id<Host> {
    key.public().to_string().parse().expect("a host id")
}

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

fn system(path: &str) -> System {
    System::from(path.parse::<StorePath>().expect("a store path"))
}

/// Binds an endpoint under `key` on loopback alone, with relays disabled, finding others through
/// `lookup`.
async fn endpoint(key: SecretKey, lookup: &MemoryLookup) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("a loopback address")
        .address_lookup(lookup.clone())
        .bind()
        .await
        .expect("an endpoint")
}

/// Appends `payload` to its topic as `author`.
async fn append<T: Payload>(log: &Log, payload: &T) {
    log.writer::<T>()
        .await
        .expect("a writer")
        .append(payload)
        .await
        .expect("an append");
}

/// One host of the test cluster: its listener's address, its log client, and what keeps it
/// serving.
struct Member {
    address: SocketAddr,
    log: Log,
    _router: Router,
    _components: TempDir,
}

impl Member {
    /// Serves `components`, each `(app, fixture)`, as the host of `key`, reading the log through
    /// `server`, answering forwarded requests on its endpoint.
    async fn start(
        key: SecretKey,
        lookup: &MemoryLookup,
        server: &Server,
        declarations: watch::Receiver<Newest<Declaration>>,
        components: &[(&str, &str)],
    ) -> Member {
        let built = std::env::var("BELMONT_APPS_COMPONENTS")
            .expect("BELMONT_APPS_COMPONENTS names the built components");
        let directory = tempfile::tempdir().expect("a directory");
        for (app, fixture) in components {
            std::fs::copy(
                Path::new(&built).join(format!("{fixture}.wasm")),
                directory.path().join(format!("{app}.wasm")),
            )
            .expect("a component");
        }
        let log = server.client(key.public());
        let endpoint = endpoint(key, lookup).await;
        lookup.add_endpoint_info(endpoint.addr());
        let apps = Apps::new(
            directory.path(),
            log.clone(),
            endpoint.clone(),
            declarations,
        )
        .expect("the apps");
        let router = Router::builder(endpoint)
            .accept(apps::ALPN, apps.clone())
            .spawn();
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(apps.serve(listener));
        Member {
            address,
            log,
            _router: router,
            _components: directory,
        }
    }

    /// Returns the status and body of `GET <path>` with the host name `host`.
    async fn get(&self, host: &str, path: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(self.address)
            .await
            .expect("a connection");
        let request = format!("GET {path} HTTP/1.0\r\nHost: {host}\r\n\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("a request");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .await
            .expect("a response");
        let (head, body) = response.split_once("\r\n\r\n").expect("a head and a body");
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok())
            .expect("a status");
        (status, body.to_owned())
    }
}

/// The test cluster: hosts `server`, `dev` and `edge`; `server` runs `status` and `files`, the
/// filesystem fixture, and `dev` runs `log`, the `topics` fixture. The log holds one declaration.
struct Cluster {
    server: Member,
    dev: Member,
    operator: Log,
    log: Server,
    _store: TempDir,
}

impl Cluster {
    async fn start() -> Cluster {
        let (server_key, dev_key, edge_key, operator_key) = (key(1), key(2), key(3), key(4));
        let hosts = BTreeMap::from([
            (name("server"), id(&server_key)),
            (name("dev"), id(&dev_key)),
            (name("edge"), id(&edge_key)),
        ]);
        let roles = Roles {
            log: name("server"),
            provisioner: None,
            object: BTreeSet::from([name("server")]),
            builder: vec![name("server")],
        };
        let app = |host: &str, domain: Option<&str>| App {
            hosts: BTreeSet::from([name(host)]),
            domain: domain.map(str::to_owned),
        };
        let apps = BTreeMap::from([
            (name("status"), app("server", Some("status.example.dev"))),
            (name("files"), app("server", None)),
            (name("log"), app("dev", None)),
        ]);
        let operator_id: EndpointId = operator_key.public();
        let topology =
            Topology::new(hosts, roles, apps, BTreeSet::from([operator_id])).expect("a topology");

        let store = tempfile::tempdir().expect("a directory");
        let log = Server::open(store.path(), Access::from(&topology)).expect("the log");
        let operator = log.client(operator_id);
        let declaration = Declaration {
            source: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-source"
                .parse()
                .expect("a store path"),
            closure: Closure::from(iroh_blobs::Hash::from_bytes([0x0e; 32])),
            belmont: String::from("github:012-dev/belmont/0123abc").into(),
            topology,
        };
        append(&operator, &declaration).await;
        let declarations = operator
            .fold::<Declaration, Newest<Declaration>>()
            .await
            .expect("the declarations");

        let lookup = MemoryLookup::new();
        let server = Member::start(
            server_key,
            &lookup,
            &log,
            declarations.clone(),
            &[("status", "status"), ("files", "filesystem")],
        )
        .await;
        let dev = Member::start(dev_key, &lookup, &log, declarations, &[("log", "topics")]).await;
        Cluster {
            server,
            dev,
            operator,
            log,
            _store: store,
        }
    }
}

/// Returns the table row of host `name` in the status page.
fn row<'a>(page: &'a str, name: &str) -> &'a str {
    let start = format!("<tr><td>{name}</td>");
    page.lines()
        .find(|line| line.starts_with(&start))
        .unwrap_or_else(|| panic!("a row for {name} in\n{page}"))
}

// The status page folds a recorded log: `server` runs the system declared for it, `dev`'s build
// failed, and `edge` failed to switch to its system. The domain routes as `<app>.localhost` does.
#[tokio::test(flavor = "multi_thread")]
async fn status_page_folds_the_system_topics() {
    let cluster = Cluster::start().await;
    let builder = &cluster.server.log;
    let closure = Closure::from(iroh_blobs::Hash::from_bytes([0x0a; 32]));
    let (server, dev, edge) = (id(&key(1)), id(&key(2)), id(&key(3)));
    for (host, result) in [
        (server, Ok((system(SYSTEM), closure))),
        (dev, Err("error: attribute 'boot' missing".to_owned())),
        (edge, Ok((system(EDGE_SYSTEM), closure))),
    ] {
        let deploy = Deploy {
            host,
            declaration: 0.into(),
            result,
        };
        append(builder, &deploy).await;
    }
    let running = Status {
        system: system(SYSTEM),
        result: Ok(()),
    };
    append(&cluster.server.log, &running).await;
    let failed = Status {
        system: system(EDGE_SYSTEM),
        result: Err("the new system did not <confirm>".to_owned()),
    };
    append(&cluster.log.client(key(3).public()), &failed).await;

    let (status, page) = cluster.server.get("status.localhost", "/").await;
    assert_eq!(status, 200, "{page}");
    let server_row = row(&page, "server");
    assert!(
        server_row.starts_with(&format!("<tr><td>server</td><td>{SYSTEM}</td>")),
        "{server_row}"
    );
    assert!(server_row.ends_with("<td>yes</td></tr>"), "{server_row}");
    let dev_row = row(&page, "dev");
    assert!(
        dev_row.contains("<td>build failed: error: attribute 'boot' missing</td>"),
        "{dev_row}"
    );
    assert!(dev_row.contains("<td>none</td>"), "{dev_row}");
    assert!(dev_row.ends_with("<td>no</td></tr>"), "{dev_row}");
    let edge_row = row(&page, "edge");
    assert!(
        edge_row.contains(&format!(
            "<td>switch to {EDGE_SYSTEM} failed: the new system did not &lt;confirm&gt;</td>"
        )),
        "{edge_row}"
    );
    assert!(edge_row.ends_with("<td>no</td></tr>"), "{edge_row}");

    let (status, by_domain) = cluster.server.get("status.example.dev:8080", "/").await;
    assert_eq!((status, by_domain), (200, page));
}

// Each request runs in a fresh instance that reads the log as the request arrives: a record
// appended between two requests is in the second response. The instance's clock reads the
// Unix epoch.
#[tokio::test(flavor = "multi_thread")]
async fn second_request_sees_a_record_appended_between() {
    let cluster = Cluster::start().await;
    let (status, before) = cluster
        .dev
        .get("log.localhost", "/read/app/log/notes")
        .await;
    assert_eq!((status, before.as_str()), (200, ""));
    let mut writer = cluster
        .dev
        .log
        .open("app/log/notes")
        .await
        .expect("a writer of the app's topic");
    let offset = writer.append(b"between").await.expect("an append");
    let (status, after) = cluster
        .dev
        .get("log.localhost", "/read/app/log/notes")
        .await;
    assert_eq!(
        (status, after),
        (200, format!("{offset} {} between\n", key(2).public()))
    );

    let (status, time) = cluster.dev.get("log.localhost", "/time").await;
    assert_eq!(
        (status, time.as_str()),
        (200, "SystemTime { tv_sec: 0, tv_nsec: 0 }\n")
    );
}

// An app appends to its own topics, under `app/<name>/`, and is refused any other: another app's
// and a system topic.
#[tokio::test(flavor = "multi_thread")]
async fn append_outside_the_apps_topics_is_refused() {
    let cluster = Cluster::start().await;
    let (status, offset) = cluster
        .dev
        .get("log.localhost", "/append/app/log/notes")
        .await;
    assert_eq!(status, 200, "{offset}");
    let (_, notes) = cluster
        .dev
        .get("log.localhost", "/read/app/log/notes")
        .await;
    assert_eq!(
        notes,
        format!(
            "{} {} /append/app/log/notes\n",
            offset.trim(),
            key(2).public()
        )
    );
    for topic in ["app/status/notes", "status"] {
        let (status, refusal) = cluster
            .dev
            .get("log.localhost", &format!("/append/{topic}"))
            .await;
        assert_eq!(
            (status, refusal),
            (
                403,
                format!("expected a topic under `app/log/`, found `{topic}`\n")
            )
        );
    }
    let statuses = cluster
        .operator
        .history(Status::TOPIC, 0.into())
        .await
        .expect("the status topic");
    assert!(statuses.is_empty(), "{statuses:?}");
}

// A component importing `wasi:filesystem` is refused as it loads, and its app answers the error,
// which names the import.
#[tokio::test(flavor = "multi_thread")]
async fn component_importing_the_filesystem_is_refused() {
    let cluster = Cluster::start().await;
    let (status, refusal) = cluster.server.get("files.localhost", "/").await;
    assert_eq!(status, 500, "{refusal}");
    assert!(
        refusal.starts_with("app `files` failed to load: "),
        "{refusal}"
    );
    assert!(refusal.contains("wasi:filesystem/"), "{refusal}");
}

// A request for an app this host does not run is forwarded over iroh to the app's host, whose
// component answers; a forwarded request goes no further.
#[tokio::test(flavor = "multi_thread")]
async fn request_for_another_hosts_app_is_forwarded() {
    let cluster = Cluster::start().await;
    let (status, appended) = cluster
        .server
        .get("log.localhost", "/append/app/log/notes")
        .await;
    assert_eq!(status, 200, "{appended}");
    let (status, notes) = cluster
        .server
        .get("log.localhost", "/read/app/log/notes")
        .await;
    assert_eq!(
        (status, notes),
        (
            200,
            format!(
                "{} {} /append/app/log/notes\n",
                appended.trim(),
                key(2).public()
            )
        )
    );
    let (status, page) = cluster.dev.get("status.localhost", "/").await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("<tr><td>server</td>"), "{page}");
}

// A host name no app answers at is a 404 that names it.
#[tokio::test(flavor = "multi_thread")]
async fn unknown_host_name_is_not_found() {
    let cluster = Cluster::start().await;
    for host in ["nothing.localhost", "example.dev"] {
        let (status, body) = cluster.server.get(host, "/").await;
        assert_eq!(
            (status, body),
            (404, format!("no app answers at `{host}`\n"))
        );
    }
}
