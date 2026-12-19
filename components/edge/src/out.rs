//! The way out: a request to the internet, sent over TLS to an address that is not local, and a
//! connection to such an address for the host software's proxy.
//!
//! The kernel links each component's `wasi:http/client` to [`send`], having admitted the request
//! by the caller's `http` grant. The edge resolves the request's host, refuses every [`local`]
//! address, verifies the host's certificate against webpki's roots and the setting [`ROOTS`], and
//! speaks HTTP/1.1.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::tcp::Tcp;
use http::uri::Scheme;
use http::{HeaderValue, Request, Response, header};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use wasip3::http::types::{self, ErrorCode};
use wasip3::http_compat::{
    RequestOptionsExtension, http_from_wasi_request, http_into_wasi_response,
};
use wasip3::sockets::ip_name_lookup::resolve_addresses;
use wasip3::sockets::types::IpAddress;

use crate::io::within;

/// The setting that lists the roots trusted beside webpki's, as PEM: none in a release, the
/// simulation's own in a test.
pub(crate) const ROOTS: &str = "roots";

/// The port of a request to the internet whose authority states none.
const HTTPS: u16 = 443;

/// The longest a request takes to connect, TLS included, where it sets no connect timeout.
const CONNECT: Duration = Duration::from_secs(60);

/// The longest a response's head takes to arrive, where the request sets no first-byte timeout.
const FIRST_BYTE: Duration = Duration::from_secs(600);

/// Sends `request`, a component's, to the internet, and returns the response.
///
/// # Errors
///
/// Returns the [`ErrorCode`] of the step that failed ([`fetch`]).
pub(crate) async fn send(request: types::Request) -> Result<types::Response, ErrorCode> {
    let request = http_from_wasi_request(request)?;
    let response = fetch(request).await?;
    http_into_wasi_response(response)
}

/// Sends `request` over TLS to its authority, which must name `https` and an address that is
/// not [`local`], and returns the response, whose body is read as it arrives. Connecting, TLS
/// included, takes at most the request's connect timeout, `CONNECT` where it sets none, and the
/// response's head arrives within its first-byte timeout, `FIRST_BYTE` where it sets none.
///
/// # Errors
///
/// Returns [`ErrorCode::HttpRequestDenied`] for a request not over `https`,
/// [`ErrorCode::HttpRequestUriInvalid`] for one with no host, the errors of [`connect`], the
/// TLS errors, [`ErrorCode::ConnectionTimeout`] and [`ErrorCode::HttpResponseTimeout`] past the
/// timeouts, and [`ErrorCode::HttpProtocolError`] if the response is not HTTP.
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

/// Connects to `port` of `host`, a DNS name or an address, at the first address it resolves to
/// that is not [`local`].
///
/// # Errors
///
/// Returns [`ErrorCode::DnsError`] if the name does not resolve,
/// [`ErrorCode::DestinationIpProhibited`] if every address it resolves to is local, and
/// [`ErrorCode::ConnectionRefused`] if the connection fails.
pub(crate) async fn connect(host: &str, port: u16) -> Result<Tcp, ErrorCode> {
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
            .map(address)
            .collect(),
    };
    let address = (addresses.into_iter())
        .find(|address| !local(*address))
        .ok_or(ErrorCode::DestinationIpProhibited)?;
    Tcp::connect(SocketAddr::new(address, port))
        .await
        .map_err(|_| ErrorCode::ConnectionRefused)
}

/// Converts `address` from the `wasi:sockets` type.
fn address(address: IpAddress) -> IpAddr {
    match address {
        IpAddress::Ipv4((a, b, c, d)) => IpAddr::V4(Ipv4Addr::new(a, b, c, d)),
        IpAddress::Ipv6((a, b, c, d, e, f, g, h)) => {
            IpAddr::V6(Ipv6Addr::new(a, b, c, d, e, f, g, h))
        }
    }
}

/// Returns the TLS configuration of a request: webpki's roots and those of the setting
/// [`ROOTS`], read once, and HTTP/1.1.
///
/// # Errors
///
/// Returns [`ErrorCode::InternalError`] if the setting cannot be read.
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

/// Returns the `wasi:http` error for a TLS handshake that failed with `error`.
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

/// Returns whether `address` is local: an address of the host itself, of the networks it is on,
/// or of no single host, which no request to the internet reaches.
///
/// An IPv4 address is local if it is loopback (`127.0.0.0/8`), private (RFC 1918), link-local
/// (`169.254.0.0/16`), shared (`100.64.0.0/10`, RFC 6598), in "this network" (`0.0.0.0/8`),
/// multicast, or the broadcast address. An IPv6 address is local if it is loopback, unspecified,
/// unique local (`fc00::/7`), link-local, multicast, or in NAT64's local-use prefix
/// (`64:ff9b:1::/48`, RFC 8215), and an IPv6 address that embeds an IPv4 address (IPv4-mapped,
/// IPv4-compatible, or NAT64's well-known prefix `64:ff9b::/96`) is local if that address is.
pub(crate) fn local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => local_v4(address),
        IpAddr::V6(address) => match embedded(address) {
            Some(embedded) => local_v4(embedded),
            None => {
                let [first, second, third, ..] = address.segments();
                address.is_unique_local()
                    || address.is_unicast_link_local()
                    || address.is_multicast()
                    || (first, second, third) == (0x64, 0xff9b, 1)
            }
        },
    }
}

/// Returns whether the IPv4 address `address` is [`local`].
fn local_v4(address: Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();
    address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || (first == 100 && (second & 0xc0) == 64)
        || first == 0
        || address.is_multicast()
        || address.is_broadcast()
}

/// Returns the IPv4 address embedded in `address`, if it is IPv4-mapped, IPv4-compatible
/// (including the loopback and unspecified addresses) or in NAT64's well-known prefix.
fn embedded(address: Ipv6Addr) -> Option<Ipv4Addr> {
    const NAT64: [u16; 6] = [0x64, 0xff9b, 0, 0, 0, 0];
    if address.segments()[..6] == NAT64 {
        let [.., a, b, c, d] = address.octets();
        return Some(Ipv4Addr::new(a, b, c, d));
    }
    address.to_ipv4()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_local_where_it_is_of_the_host_its_networks_or_no_one_host() {
        let table = [
            ("127.0.0.1", true),
            ("10.0.0.1", true),
            ("172.16.0.1", true),
            ("192.168.1.1", true),
            ("169.254.169.254", true),
            ("100.64.0.1", true),
            ("100.127.255.255", true),
            ("0.0.0.0", true),
            ("224.0.0.1", true),
            ("255.255.255.255", true),
            ("::1", true),
            ("::", true),
            ("fd00::1", true),
            ("fe80::1", true),
            ("ff02::1", true),
            ("::ffff:127.0.0.1", true),
            ("::ffff:10.0.0.1", true),
            ("::127.0.0.1", true),
            ("64:ff9b::7f00:1", true),
            ("64:ff9b:1::8c52:7006", true),
            ("140.82.112.6", false),
            ("100.63.255.255", false),
            ("100.128.0.1", false),
            ("172.32.0.1", false),
            ("192.0.2.1", false),
            ("2606:50c0:8000::154", false),
            ("::ffff:140.82.112.6", false),
            ("64:ff9b::8c52:7006", false),
        ];
        for (text, expected) in table {
            let address: IpAddr = text.parse().expect("an address");
            assert_eq!(local(address), expected, "{text}");
        }
    }
}
