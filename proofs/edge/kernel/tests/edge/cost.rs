//! The cost of TLS in the guest, against native rustls on the same provider (ring), certificate
//! and machine: a full TLS 1.3 handshake's time, the throughput of a 50 MiB response body, and the
//! size of the built gateway. Printed; run with `--nocapture`.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body::Frame;
use http_body_util::{BodyExt as _, Empty, StreamBody};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rustls::client::Resumption;
use rustls::pki_types::ServerName;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use super::SITE;

/// The size of the measured response body.
const BIG: u64 = 50 * 1024 * 1024;

/// The handshakes measured on each side.
const HANDSHAKES: usize = 200;

/// Starts a native rustls and hyper server of `pki` on a loopback port that answers any request
/// with [`BIG`] zero bytes in frames of 64 KiB, as the guests do; returns its port.
async fn native(pki: &super::Pki) -> u16 {
    let mut config = super::passthrough::server_config(pki);
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let port = listener.local_addr().expect("its address").port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let service = service_fn(|_request| async {
                    static ZEROS: [u8; 64 * 1024] = [0; 64 * 1024];
                    let frames = (0..BIG).step_by(ZEROS.len()).map(|sent| {
                        let length = (BIG - sent).min(ZEROS.len() as u64) as usize;
                        Ok::<_, Infallible>(Frame::data(Bytes::from_static(&ZEROS[..length])))
                    });
                    let body = StreamBody::new(futures::stream::iter(frames));
                    Ok::<_, Infallible>(http::Response::new(body))
                });
                let connection = hyper::server::conn::http1::Builder::new();
                let _ = connection
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            });
        }
    });
    port
}

/// Returns a client configuration trusting `pki`'s authority, without resumption, offering
/// HTTP/1.1, and limited to `suites` where any are named.
fn client(pki: &super::Pki, suites: &[rustls::SupportedCipherSuite]) -> Arc<rustls::ClientConfig> {
    #[allow(deprecated)]
    let mut provider = rustls::crypto::ring::default_provider();
    if !suites.is_empty() {
        provider.cipher_suites = suites.to_vec();
    }
    let mut roots = rustls::RootCertStore::empty();
    for certificate in rustls::pki_types::pem::PemObject::pem_slice_iter(pki.authority.as_bytes()) {
        roots.add(certificate.expect("PEM")).expect("a root");
    }
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.resumption = Resumption::disabled();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

/// Returns the time of each of [`HANDSHAKES`] full handshakes with `port`, each on a new TCP
/// connection, the connect included.
async fn handshakes(config: &Arc<rustls::ClientConfig>, port: u16) -> Vec<Duration> {
    let connector = TlsConnector::from(Arc::clone(config));
    let mut times = Vec::with_capacity(HANDSHAKES);
    for index in 0..HANDSHAKES + 20 {
        let started = Instant::now();
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connected");
        let name = ServerName::try_from(SITE).expect("a name");
        let tls = connector.connect(name, tcp).await.expect("a handshake");
        let elapsed = started.elapsed();
        drop(tls);
        // The first handshakes warm both sides.
        if index >= 20 {
            times.push(elapsed);
        }
    }
    times.sort();
    times
}

/// Fetches `path` from `port` over HTTP/1.1 and TLS by `config`; returns the bytes read, the time
/// from the request to the body's end, and the suite negotiated.
async fn fetch(
    config: &Arc<rustls::ClientConfig>,
    port: u16,
    path: &str,
) -> (u64, Duration, String) {
    let connector = TlsConnector::from(Arc::clone(config));
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connected");
    let name = ServerName::try_from(SITE).expect("a name");
    let tls = connector.connect(name, tcp).await.expect("a handshake");
    let suite = format!(
        "{:?}",
        tls.get_ref()
            .1
            .negotiated_cipher_suite()
            .expect("a suite")
            .suite()
    );
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .expect("HTTP/1.1");
    tokio::spawn(connection);
    let request = http::Request::get(path)
        .header(http::header::HOST, SITE)
        .body(Empty::<Bytes>::new())
        .expect("a request");
    let started = Instant::now();
    let response = sender.send_request(request).await.expect("a response");
    let mut body = response.into_body();
    let mut read = 0;
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.expect("a frame").into_data() {
            read += data.len() as u64;
        }
    }
    (read, started.elapsed(), suite)
}

/// Returns the best throughput of five fetches, in MiB/s, and the suite.
async fn throughput(config: &Arc<rustls::ClientConfig>, port: u16, path: &str) -> (f64, String) {
    let mut best = 0f64;
    let mut suite = String::new();
    for _ in 0..5 {
        let (read, elapsed, negotiated) = fetch(config, port, path).await;
        assert_eq!(read, BIG);
        best = best.max(read as f64 / (1024.0 * 1024.0) / elapsed.as_secs_f64());
        suite = negotiated;
    }
    (best, suite)
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[tokio::test(flavor = "multi_thread")]
async fn tls_in_the_guest_against_native() {
    let size = std::fs::metadata(super::guest("gateway"))
        .expect("the built gateway")
        .len();
    let started = Instant::now();
    wasmtime::component::Component::from_file(&super::EDGE.engine, super::guest("gateway"))
        .expect("the gateway compiles");
    println!(
        "gateway component: {size} bytes ({:.2} MiB); Cranelift compiles it in {:.0} ms",
        size as f64 / (1024.0 * 1024.0),
        milliseconds(started.elapsed()),
    );

    let gateway = super::gateway(&[], Vec::new(), Default::default()).await;
    let native = native(&gateway.pki).await;
    let config = client(&gateway.pki, &[]);

    let guest = handshakes(&config, gateway.port).await;
    let host = handshakes(&config, native).await;
    let mean = |times: &[Duration]| times.iter().sum::<Duration>() / times.len() as u32;
    println!(
        "full TLS 1.3 handshake, connect included, X25519, ECDSA P-256: guest median {:.3} ms mean {:.3} ms; native median {:.3} ms mean {:.3} ms",
        milliseconds(guest[guest.len() / 2]),
        milliseconds(mean(&guest)),
        milliseconds(host[host.len() / 2]),
        milliseconds(mean(&host)),
    );

    let path = format!("/big?{BIG}");
    let gateway_path = format!("/gateway/big?{BIG}");
    let suites: [(&str, Vec<rustls::SupportedCipherSuite>); 2] = [
        ("default", Vec::new()),
        (
            "ChaCha20",
            vec![rustls::crypto::ring::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256],
        ),
    ];
    for (named, suites) in suites {
        let config = client(&gateway.pki, &suites);
        let (through_service, suite) = throughput(&config, gateway.port, &path).await;
        let (gateway_alone, _) = throughput(&config, gateway.port, &gateway_path).await;
        let (native_alone, _) = throughput(&config, native, "/").await;
        println!(
            "50 MiB response, {named} ({suite}): guest gateway from guest service {through_service:.0} MiB/s; guest gateway alone {gateway_alone:.0} MiB/s; native {native_alone:.0} MiB/s",
        );
    }
}
