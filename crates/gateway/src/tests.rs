//! A gateway and a host that runs an app, in one process over iroh on loopback, the gateway's
//! certificates from the ACME crate's test CA.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::FutureExt as _;
use http::{Request, StatusCode};
use http_body_util::{BodyExt as _, Empty};
use hyper_util::rt::TokioIo;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode, SecretKey};
use protocol::process;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls_acme::AcmeConfig;
use tokio_rustls_acme::caches::TestCache;

use crate::{ALPN, Caller, Gateway, Handler, Origin, answer};

/// The domain the app runs at, on the other host.
const REMOTE: &str = "example.org";

/// The domain the app runs at, on the gateway's own host.
const LOCAL: &str = "local.example.org";

/// Binds an endpoint under `key` on loopback with relays disabled, which `lookup` finds.
async fn endpoint(key: u8, lookup: &MemoryLookup) -> Endpoint {
    let endpoint = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("a loopback address")
        .address_lookup(lookup.clone())
        .secret_key(SecretKey::from_bytes(&[key; 32]))
        .bind()
        .await
        .expect("an endpoint");
    lookup.add_endpoint_info(endpoint.addr());
    endpoint
}

/// Returns the handler of an app answering with its name, the request's path and its caller.
fn echo(name: &'static str) -> Handler {
    Arc::new(move |request, caller| {
        let path = request.uri().path().to_owned();
        async move { answer(StatusCode::OK, format!("{name} {path} {caller:?}")) }.boxed()
    })
}

/// A client of the gateway: TLS trusting `ca`, HTTP/1.1.
struct Client {
    tls: TlsConnector,
    https: SocketAddr,
}

impl Client {
    /// Sends `GET path` to `name` with `Host: host`, and returns the status and the body.
    async fn get(&self, name: &str, host: &str, path: &str) -> (StatusCode, String, SocketAddr) {
        let tcp = TcpStream::connect(self.https).await.expect("a connection");
        let local = tcp.local_addr().expect("an address");
        let server = ServerName::try_from(name.to_owned()).expect("a name");
        let tls = self.tls.connect(server, tcp).await.expect("a handshake");
        let (mut sender, driver) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .expect("an HTTP connection");
        tokio::spawn(driver);
        let request = Request::get(path)
            .header(http::header::HOST, host)
            .body(Empty::<Bytes>::new())
            .expect("a request");
        let response = sender.send_request(request).await.expect("a response");
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("a body")
            .to_bytes();
        (
            status,
            String::from_utf8(body.to_vec()).expect("text"),
            local,
        )
    }
}

// A request to an app's domain reaches the app on the host that runs it, over iroh, or on the
// gateway's own host in process, as the client at its address; a request naming another domain
// than its connection's is answered 421; a name with no route gets no TLS; port 80 redirects to
// HTTPS. An endpoint the origin does not trust is the caller, whatever it names.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_reaches_its_app_on_the_host_that_runs_it() {
    let lookup = MemoryLookup::new();
    let gateway = endpoint(1, &lookup).await;
    let host = endpoint(2, &lookup).await;
    let gateway_id = gateway.id();
    let origin = Origin::new(
        BTreeMap::from([(REMOTE.to_owned(), echo("remote"))]),
        move |id| *id == gateway_id,
    );
    let router = Router::builder(host.clone()).accept(ALPN, origin).spawn();

    let route = |app: &str, host: &Endpoint| process::Route {
        app: app.to_owned(),
        hosts: vec![host.id().to_string().parse().expect("a host's id")],
    };
    let routes = process::Gateway {
        routes: BTreeMap::from([
            (REMOTE.to_owned(), route("remote", &host)),
            (LOCAL.to_owned(), route("local", &gateway)),
        ]),
    };
    let local = Origin::new(BTreeMap::from([(LOCAL.to_owned(), echo("local"))]), |_| {
        false
    });
    // Each domain's certificate comes from a test CA of its own, which the client trusts.
    let caches = [REMOTE, LOCAL].map(|domain| (domain, TestCache::<std::io::Error>::new()));
    let mut roots = rustls::RootCertStore::empty();
    for (_, cache) in &caches {
        let certificate = CertificateDer::from_pem_slice(cache.ca_pem().as_bytes());
        roots.add(certificate.expect("a CA")).expect("a root");
    }
    let caches = Mutex::new(BTreeMap::from(caches));
    let acme = |domain: &str| {
        let cache = caches.lock().expect("the caches").remove(domain);
        AcmeConfig::new([domain]).cache(cache.expect("a cache of each domain"))
    };
    let edge = Gateway::with_acme(gateway.clone(), &routes, local, acme).expect("a gateway");
    let http = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("port 80");
    let https = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("port 443");
    let (http_address, https_address) = (
        http.local_addr().expect("an address"),
        https.local_addr().expect("an address"),
    );
    let serving = tokio::spawn(edge.serve(http, https));

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let client = Client {
        tls: TlsConnector::from(Arc::new(config)),
        https: https_address,
    };

    // The certificate is the test cache's once its state has loaded it; until then the
    // handshake fails.
    let (status, body, from) = loop {
        let tcp = TcpStream::connect(https_address)
            .await
            .expect("a connection");
        let server = ServerName::try_from(REMOTE.to_owned()).expect("a name");
        if client.tls.connect(server, tcp).await.is_ok() {
            break client.get(REMOTE, REMOTE, "/page").await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, format!("remote /page {:?}", Caller::Client(from)));

    let (status, body, from) = client.get(LOCAL, LOCAL, "/").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, format!("local / {:?}", Caller::Client(from)));

    let (status, body, _) = client.get(REMOTE, LOCAL, "/").await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST, "{body}");

    let tcp = TcpStream::connect(https_address)
        .await
        .expect("a connection");
    let unknown = ServerName::try_from("other.example.org").expect("a name");
    assert!(client.tls.connect(unknown, tcp).await.is_err());

    let tcp = TcpStream::connect(http_address)
        .await
        .expect("a connection");
    let (mut sender, driver) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .expect("an HTTP connection");
    tokio::spawn(driver);
    let request = Request::get("/a?b")
        .header(http::header::HOST, REMOTE)
        .body(Empty::<Bytes>::new())
        .expect("a request");
    let response = sender.send_request(request).await.expect("a response");
    assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        response.headers()[http::header::LOCATION],
        "https://example.org/a?b"
    );

    // A host's endpoint the origin does not trust names no client: it is the caller.
    let stranger = endpoint(3, &lookup).await;
    let connection = stranger
        .connect(host.addr(), ALPN)
        .await
        .expect("a connection");
    let (send, receive) = connection.open_bi().await.expect("a stream");
    let (mut sender, driver) =
        hyper::client::conn::http1::handshake(TokioIo::new(tokio::io::join(receive, send)))
            .await
            .expect("an HTTP connection");
    tokio::spawn(driver);
    let request = Request::get("/")
        .header(http::header::HOST, REMOTE)
        .header(http::header::FORWARDED, "for=\"192.0.2.1:1\"")
        .body(Empty::<Bytes>::new())
        .expect("a request");
    let response = sender.send_request(request).await.expect("a response");
    let body = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    let caller = Caller::Endpoint(stranger.id());
    assert_eq!(body, format!("remote / {caller:?}").as_bytes());

    serving.abort();
    router.shutdown().await.expect("the router stops");
}
