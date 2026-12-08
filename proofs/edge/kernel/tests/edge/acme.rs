//! Certificates in the guest: an ACME order run by the gateway through `wasi:http/client` against
//! Pebble, its TLS-ALPN-01 challenge answered by the gateway's own listener, and the certificate it
//! is issued served from then on.
//!
//! Pebble and its DNS server, `pebble-challtestsrv`, are nixpkgs' `pebble`: `$PEBBLE` names its
//! store path, else it is built by `nix build nixpkgs#pebble`.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use edge::web::{Client, HttpRequest, HttpResponse};
use http_body_util::{BodyExt as _, Full};
use rustls::pki_types::ServerName;
use rustls::pki_types::pem::PemObject as _;
use tokio::process::{Child, Command};
use tokio_rustls::TlsConnector;
use wasmtime_wasi_http::Error;

/// The name the gateway orders a certificate for; Pebble's DNS answers it with 127.0.0.1.
const DOMAIN: &str = "edge.test";

/// Returns nixpkgs' `pebble` package.
fn pebble() -> PathBuf {
    if let Some(path) = std::env::var_os("PEBBLE") {
        return path.into();
    }
    let built = std::process::Command::new("nix")
        .args(["build", "nixpkgs#pebble", "--no-link", "--print-out-paths"])
        .output()
        .expect("nix builds pebble");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    PathBuf::from(String::from_utf8(built.stdout).expect("a path").trim())
}

/// Returns a transport that sends a request with `client`, its bodies whole.
fn transport(client: reqwest::Client) -> edge::web::Transport {
    Arc::new(move |request: HttpRequest| {
        let client = client.clone();
        Box::pin(async move {
            let internal = |error: String| Error::InternalError(Some(error));
            let (parts, body) = request.into_parts();
            let body = body.collect().await?.to_bytes();
            let sent = client
                .request(parts.method, parts.uri.to_string())
                .headers(parts.headers)
                .body(body)
                .send()
                .await
                .map_err(|error| internal(format!("{error:#}")))?;
            let (status, headers) = (sent.status(), sent.headers().clone());
            let body = sent
                .bytes()
                .await
                .map_err(|error| internal(error.to_string()))?;
            let mut response: HttpResponse = http::Response::new(
                Full::new(body)
                    .map_err(|never| match never {})
                    .boxed_unsync(),
            );
            *response.status_mut() = status;
            *response.headers_mut() = headers;
            Ok(response)
        })
    })
}

/// Pebble and its DNS server, killed when dropped.
struct Pebble {
    _dns: Child,
    _pebble: Child,
    directory: String,
    management: u16,
    client: reqwest::Client,
}

/// Starts Pebble, validating TLS-ALPN-01 on `tls_port`, its own HTTPS by `pki`.
async fn start(tls_port: u16, pki: &super::Pki, directory: &std::path::Path) -> Pebble {
    let package = pebble();
    let dns = super::free_port();
    let dns_server = Command::new(package.join("bin/pebble-challtestsrv"))
        .args(["-dnsserver", &format!("127.0.0.1:{dns}")])
        .args(["-defaultIPv4", "127.0.0.1", "-defaultIPv6", ""])
        .args(["-http01", "", "-https01", "", "-tlsalpn01", "", "-doh", ""])
        .args(["-management", &format!("127.0.0.1:{}", super::free_port())])
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("challtestsrv starts");

    let (listen, management) = (super::free_port(), super::free_port());
    std::fs::write(directory.join("cert.pem"), &pki.certificate).expect("written");
    std::fs::write(directory.join("key.pem"), &pki.key).expect("written");
    let config = serde_json::json!({
        "pebble": {
            "listenAddress": format!("127.0.0.1:{listen}"),
            "managementListenAddress": format!("127.0.0.1:{management}"),
            "certificate": directory.join("cert.pem"),
            "privateKey": directory.join("key.pem"),
            "httpPort": super::free_port(),
            "tlsPort": tls_port,
            "ocspResponderURL": "",
            "externalAccountBindingRequired": false,
        }
    });
    std::fs::write(directory.join("pebble.json"), config.to_string()).expect("written");
    let pebble = Command::new(package.join("bin/pebble"))
        .arg("-config")
        .arg(directory.join("pebble.json"))
        .args(["-dnsserver", &format!("127.0.0.1:{dns}")])
        .env("PEBBLE_VA_NOSLEEP", "1")
        .env("PEBBLE_WFE_NONCEREJECT", "0")
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("pebble starts");

    super::ring();
    let authority = reqwest::Certificate::from_pem(pki.authority.as_bytes()).expect("PEM");
    let client = reqwest::Client::builder()
        .tls_certs_only([authority])
        .build()
        .expect("a client");
    let directory = format!("https://127.0.0.1:{listen}/dir");
    super::within(30, async {
        while client.get(&directory).send().await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    Pebble {
        _dns: dns_server,
        _pebble: pebble,
        directory,
        management,
        client,
    }
}

// The gateway orders a certificate for `edge.test` from Pebble: its account key and JWS signing,
// the CSR and its key are the guest's, every request goes through `wasi:http/client`, and Pebble
// validates TLS-ALPN-01 against the gateway's listener. The gateway then serves the certificate,
// which verifies against Pebble's root.
#[tokio::test(flavor = "multi_thread")]
async fn the_gateway_orders_and_serves_a_certificate_by_acme() {
    let files = tempfile::tempdir().expect("a directory");
    let pebble_pki = super::pki(&["127.0.0.1", "localhost"]);
    super::ring();
    let authority = reqwest::Certificate::from_pem(pebble_pki.authority.as_bytes()).expect("PEM");
    let to_pebble = reqwest::Client::builder()
        .tls_certs_only([authority])
        .build()
        .expect("a client");
    let client = Client {
        hosts: vec!["127.0.0.1".to_owned()],
        send: Some(transport(to_pebble)),
    };
    let gateway = super::gateway(&[], Vec::new(), client).await;
    let pebble = start(gateway.port, &pebble_pki, files.path()).await;

    let order = gateway
        .instance
        .func::<(String, String), (Result<String, String>,)>("order")
        .await
        .expect("`order`");
    let ordered = gateway
        .instance
        .call_func(order, (pebble.directory.clone(), DOMAIN.to_owned()));
    let (chain,) = super::within(60, ordered).await.expect("the guest answers");
    let chain = chain.expect("the order completes");
    assert!(chain.matches("BEGIN CERTIFICATE").count() >= 2, "{chain}");

    let root = format!("https://127.0.0.1:{}/roots/0", pebble.management);
    let root = pebble.client.get(root).send().await.expect("Pebble's root");
    let root = root.text().await.expect("PEM");
    let connector = TlsConnector::from(Arc::new(super::passthrough::client_config(&root)));
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", gateway.port))
        .await
        .expect("connected");
    let name = ServerName::try_from(DOMAIN).expect("a name");
    let tls = super::within(10, connector.connect(name, tcp))
        .await
        .expect("verified by Pebble's root");
    let presented = tls.get_ref().1.peer_certificates().expect("a chain")[0].clone();
    let issued = rustls::pki_types::CertificateDer::from_pem_slice(chain.as_bytes()).expect("PEM");
    assert_eq!(presented, issued);
}
