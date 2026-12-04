//! Test support, behind the `test-utils` feature: [`Client`], an HTTPS client of a gateway whose
//! certificates come from [`Gateway::with_test_ca`](crate::Gateway::with_test_ca).

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::{BodyExt as _, Empty};
use hyper_util::rt::TokioIo;
use rustls::RootCertStore;
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

/// A client of the gateway serving HTTPS at an address: TLS trusting given roots, HTTP/1.1.
#[derive(Clone)]
pub struct Client {
    pub(crate) tls: TlsConnector,
    https: SocketAddr,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("https", &self.https)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Returns a client of the gateway serving HTTPS at `https`, trusting `roots`.
    #[must_use]
    pub fn new(https: SocketAddr, roots: RootCertStore) -> Client {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports rustls' default protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Client {
            tls: TlsConnector::from(Arc::new(config)),
            https,
        }
    }

    /// Sends `GET path` with `Host: host` over a connection whose ClientHello names `name`, and
    /// returns the status, the body and the client's address; `None` if the handshake fails, as
    /// it does while the gateway holds no certificate for `name`.
    ///
    /// # Panics
    ///
    /// Panics if the connection fails after the handshake.
    pub async fn get(
        &self,
        name: &str,
        host: &str,
        path: &str,
    ) -> Option<(StatusCode, String, SocketAddr)> {
        let tcp = TcpStream::connect(self.https).await.expect("a connection");
        let local = tcp.local_addr().expect("an address");
        let server = ServerName::try_from(name.to_owned()).expect("a name");
        let tls = self.tls.connect(server, tcp).await.ok()?;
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
        let body = response.into_body().collect().await.expect("a body");
        let body = String::from_utf8_lossy(&body.to_bytes()).into_owned();
        Some((status, body, local))
    }
}
