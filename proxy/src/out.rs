//! The way out: a component's request to the internet, which the kernel has admitted, sent over TLS to an
//! address that is not [local](proxy::local).

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use http::uri::Scheme;
use http::{HeaderValue, Request, Response, header};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use locket::schema::proxy;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use wasip3::http::types::{self, ErrorCode};
use wasip3::http_compat::{
    RequestOptionsExtension, http_from_wasi_request, http_into_wasi_response,
};
use wasip3::sockets::ip_name_lookup::resolve_addresses;

use crate::io::within;
use crate::tcp::{self, Connection};

/// The setting that lists the roots trusted beside webpki's, as PEM: none in a release, the simulation's
/// own in a test.
pub(crate) const ROOTS: &str = "roots";

const HTTPS: u16 = 443;

/// The longest that connecting takes, TLS included, where the request sets no connect timeout.
const CONNECT: Duration = Duration::from_secs(60);

/// The longest that a response's head takes to arrive, where the request sets no first-byte timeout.
const FIRST_BYTE: Duration = Duration::from_secs(600);

pub(crate) async fn send(request: types::Request) -> Result<types::Response, ErrorCode> {
    let request = http_from_wasi_request(request)?;
    let response = fetch(request).await?;
    http_into_wasi_response(response)
}

/// Sends `request` over TLS to its authority, and returns the response, whose body is read as it arrives.
pub(crate) async fn fetch<B>(mut request: Request<B>) -> Result<Response<Incoming>, ErrorCode>
where
    B: http_body::Body + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    if request.uri().scheme() != Some(&Scheme::HTTPS) {
        return Err(ErrorCode::HttpRequestDenied);
    }
    let options = request.extensions().get::<RequestOptionsExtension>();
    let timeout = |set: Option<u64>, default| set.map_or(default, Duration::from_nanos);
    let connecting = timeout(
        options.and_then(|options| options.0.get_connect_timeout()),
        CONNECT,
    );
    let first_byte = timeout(
        options.and_then(|options| options.0.get_first_byte_timeout()),
        FIRST_BYTE,
    );
    let authority = (request.uri().authority().cloned()).ok_or(ErrorCode::HttpRequestUriInvalid)?;
    let connected = within(connecting, async {
        let host = authority
            .host()
            .trim_start_matches('[')
            .trim_end_matches(']');
        let tcp = connect(host, authority.port_u16().unwrap_or(HTTPS)).await?;
        let name =
            ServerName::try_from(host.to_owned()).map_err(|_| ErrorCode::HttpRequestUriInvalid)?;
        let connector = tokio_rustls::TlsConnector::from(client()?);
        let tls = connector.connect(name, tcp).await.map_err(tls)?;
        hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(|_| ErrorCode::ConnectionTerminated)
    });
    let (mut sender, connection) = connected.await.ok_or(ErrorCode::ConnectionTimeout)??;
    let named = authority.clone();
    wit_bindgen::spawn_local(async move {
        if let Err(error) = connection.await {
            eprintln!("a request to {named} ended: {error}");
        }
    });
    let path = request.uri().path_and_query().cloned();
    let origin = path.map_or_else(|| "/".parse(), |path| path.as_str().parse());
    *request.uri_mut() = origin.map_err(|_| ErrorCode::HttpRequestUriInvalid)?;
    let host =
        HeaderValue::from_str(authority.as_str()).map_err(|_| ErrorCode::HttpRequestUriInvalid)?;
    request.headers_mut().insert(header::HOST, host);
    let response = within(first_byte, sender.send_request(request)).await;
    let mut response = response
        .ok_or(ErrorCode::HttpResponseTimeout)?
        .map_err(|error| {
            if error.is_parse() {
                ErrorCode::HttpProtocolError
            } else {
                ErrorCode::ConnectionTerminated
            }
        })?;
    crate::web::hop_by_hop(response.headers_mut());
    Ok(response)
}

/// Connects to `port` of `host`, a name or an address, at the first address it resolves to that is not
/// local.
async fn connect(host: &str, port: u16) -> Result<Connection, ErrorCode> {
    let addresses = match host.parse::<IpAddr>() {
        Ok(address) => vec![address],
        Err(_) => resolve_addresses(host.to_owned())
            .await
            .map_err(|code| {
                ErrorCode::DnsError(types::DnsErrorPayload {
                    rcode: Some(format!("{code:?}")),
                    info_code: None,
                })
            })?
            .into_iter()
            .map(locket::sockets::ip_addr)
            .collect(),
    };
    let address = (addresses.into_iter())
        .find(|address| !proxy::local(*address))
        .ok_or(ErrorCode::DestinationIpProhibited)?;
    tcp::connect(SocketAddr::new(address, port))
        .await
        .map_err(|_| ErrorCode::ConnectionRefused)
}

/// Returns the TLS configuration of every request, made once.
fn client() -> Result<Arc<ClientConfig>, ErrorCode> {
    static CLIENT: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(Arc::clone(client));
    }
    let own = locket::optional_setting::<String>(ROOTS).map_err(|error| {
        ErrorCode::InternalError(Some(format!("failed to read `{ROOTS}`: {error}")))
    })?;
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for root in CertificateDer::pem_slice_iter(own.unwrap_or_default().as_bytes()).flatten() {
        if let Err(error) = roots.add(root) {
            eprintln!("a root of the setting `{ROOTS}` is refused: {error}");
        }
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::clone(CLIENT.get_or_init(|| Arc::new(config))))
}

fn tls(error: std::io::Error) -> ErrorCode {
    let failed = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<rustls::Error>());
    match failed {
        Some(rustls::Error::InvalidCertificate(_)) => ErrorCode::TlsCertificateError,
        Some(rustls::Error::AlertReceived(alert)) => {
            ErrorCode::TlsAlertReceived(types::TlsAlertReceivedPayload {
                alert_id: Some(u8::from(*alert)),
                alert_message: Some(format!("{alert:?}")),
            })
        }
        Some(_) => ErrorCode::TlsProtocolError,
        None => ErrorCode::ConnectionTerminated,
    }
}
