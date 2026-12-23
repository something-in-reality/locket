//! A client on the internet: TLS that trusts the ACME directory's CA ([`Trusted`]), and HTTP/1.1
//! over a connection ([`exchange`]).

use std::io;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper_util::rt::TokioIo;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::task::AbortOnDropHandle;

use crate::acme::provider;

/// Sends `request` over `io` using HTTP/1.1 and returns the response. The connection is served
/// until the response is read.
///
/// # Errors
///
/// Returns the error of the connection, or of a response that is not HTTP/1.1.
pub async fn exchange<T>(
    io: T,
    request: http::Request<Full<Bytes>>,
) -> io::Result<http::Response<Bytes>>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let handshake = hyper::client::conn::http1::handshake(TokioIo::new(io)).await;
    let (mut sender, connection) = handshake.map_err(io::Error::other)?;
    let _serving = AbortOnDropHandle::new(tokio::spawn(connection));
    let response = sender
        .send_request(request)
        .await
        .map_err(io::Error::other)?;
    let (parts, body) = response.into_parts();
    let body = body.collect().await.map_err(io::Error::other)?.to_bytes();
    Ok(http::Response::from_parts(parts, body))
}

/// A verifier that trusts a CA at one time.
#[derive(Debug)]
pub struct Trusted {
    verifier: Arc<WebPkiServerVerifier>,
    at: UnixTime,
}

impl Trusted {
    /// Creates a verifier that trusts `ca` at the time `at` since the Unix epoch.
    ///
    /// # Panics
    ///
    /// Panics if rustls does not accept `ca` as a root.
    #[must_use]
    pub fn new(ca: &CertificateDer<'static>, at: Duration) -> Trusted {
        let mut roots = RootCertStore::empty();
        roots.add(ca.clone()).expect("the CA is a root");
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider());
        Trusted {
            verifier: verifier.build().expect("a verifier"),
            at: UnixTime::since_unix_epoch(at),
        }
    }
}

impl ServerCertVerifier for Trusted {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.verifier.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            self.at,
        )
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.verifier.supported_verify_schemes()
    }
}
