//! Pass-through by name: the gateway reads a ClientHello's server name without terminating and
//! splices a name of its configuration to a loopback port, where a native TLS server answers with
//! its own certificate.

use std::sync::Arc;

use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// The name the gateway passes through.
const NATIVE: &str = "native.example";

/// Returns a server configuration of `pki`'s certificate.
pub(crate) fn server_config(pki: &super::Pki) -> rustls::ServerConfig {
    super::ring();
    let chain = CertificateDer::pem_slice_iter(pki.certificate.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .expect("PEM");
    let key = PrivateKeyDer::from_pem_slice(pki.key.as_bytes()).expect("PEM");
    rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .expect("a configuration")
}

/// Returns a client configuration that trusts `authority` alone.
pub(crate) fn client_config(authority: &str) -> rustls::ClientConfig {
    super::ring();
    let mut roots = rustls::RootCertStore::empty();
    for certificate in CertificateDer::pem_slice_iter(authority.as_bytes()) {
        roots.add(certificate.expect("PEM")).expect("a root");
    }
    rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

// A client names `native.example`: the gateway splices it to the native server, whose own
// certificate, of an authority the gateway never held, the client verifies; bytes go both ways. A
// client naming the gateway's own site is still terminated by the gateway.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_is_passed_through_to_its_loopback_port() {
    let native = super::pki(&[NATIVE]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let native_port = listener.local_addr().expect("its address").port();
    let acceptor = TlsAcceptor::from(Arc::new(server_config(&native)));
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let mut tls = acceptor.accept(tcp).await.expect("a handshake");
                let mut line = [0; 5];
                tls.read_exact(&mut line).await.expect("a line");
                tls.write_all(b"native:").await.expect("written");
                tls.write_all(&line).await.expect("written");
                tls.shutdown().await.expect("closed");
            });
        }
    });

    let gateway = super::gateway(
        &[],
        vec![(NATIVE.to_owned(), native_port)],
        Default::default(),
    )
    .await;
    let connector = TlsConnector::from(Arc::new(client_config(&native.authority)));
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", gateway.port))
        .await
        .expect("connected");
    let name = ServerName::try_from(NATIVE).expect("a name");
    let mut tls = super::within(10, connector.connect(name, tcp))
        .await
        .expect("a handshake");
    let presented = tls.get_ref().1.peer_certificates().expect("a certificate")[0].clone();
    let own = CertificateDer::from_pem_slice(native.certificate.as_bytes()).expect("PEM");
    assert_eq!(presented, own);
    tls.write_all(b"ping\n").await.expect("written");
    let mut answer = String::new();
    super::within(10, tls.read_to_string(&mut answer))
        .await
        .expect("read");
    assert_eq!(answer, "native:ping\n");

    // The gateway's own name is not passed through.
    let connector = TlsConnector::from(Arc::new(client_config(&gateway.pki.authority)));
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", gateway.port))
        .await
        .expect("connected");
    let name = ServerName::try_from(super::SITE).expect("a name");
    let tls = super::within(10, connector.connect(name, tcp))
        .await
        .expect("a handshake");
    let presented = tls.get_ref().1.peer_certificates().expect("a certificate")[0].clone();
    let gateways = CertificateDer::from_pem_slice(gateway.pki.certificate.as_bytes()).expect("PEM");
    assert_eq!(presented, gateways);
}
