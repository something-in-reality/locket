//! A connection carried to the host that serves it, through `locket:edge`, or served here.
//!
//! The edge that accepts a connection decides where it goes (`locket:edge`'s [`Target`]) and which
//! PROXY protocol header it begins with ([`header`]); the edge of the target's host checks the target against
//! its own declaration (`accept`): a port must be one its host's hostnames are forwarded to, the
//! challenge needs this host to be the orderer, and the internet needs it to be an edge.

use std::io;
use std::net::{IpAddr, SocketAddr};

use crate::tcp::{Duplex, Tcp};
use locket::schema::{Hostname, Name, Result};
use proxy_header::{ProxiedAddress, ProxyHeader, SslInfo, Tlv};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use wit_bindgen::StreamReader;

use crate::bindings::locket::edge::edge as peer;
pub(crate) use crate::bindings::locket::edge::edge::Target;
use crate::bindings::wit_stream;
use crate::io::{OWN, PUBLIC};
use crate::refusal::Refusal;
use crate::state::{self, Served};

/// A target, connected.
pub(crate) enum Opened {
    /// A socket of this host.
    Socket(Tcp),
    /// The ACME responder of this host.
    Challenge,
    /// The streams of a connection another host's edge serves.
    Carried(Duplex),
}

/// Returns the PROXY protocol version 2 header of a connection from `client` to `server`, an
/// address of the edge that accepted it: with the server name its ClientHello asked for, if it
/// sent one (`PP2_TYPE_AUTHORITY`), and the version of the TLS the edge ended, if it ended it
/// (`PP2_TYPE_SSL` with `PP2_CLIENT_SSL`, the version as OpenSSL names it, such as `TLSv1.3`).
///
/// # Panics
///
/// Never panics: the addresses are of one family, and each field fits its length.
pub(crate) fn header(
    client: SocketAddr,
    server: SocketAddr,
    name: Option<&Hostname>,
    terminated: Option<&'static str>,
) -> Vec<u8> {
    let (client, server) = same_family(client, server);
    let address = ProxiedAddress::stream(client, server);
    let authority = name.map(|name| Tlv::Authority(name.as_str().to_owned().into()));
    let ssl = terminated.map(|version| {
        let mut ssl = SslInfo::new(true, false, false, 0);
        ssl.append_tlv(Tlv::SslVersion(version.into()));
        Tlv::Ssl(ssl)
    });
    let header = ProxyHeader::with_tlvs(Some(address), ssl.into_iter().chain(authority));
    let mut encoded = Vec::new();
    header
        .encode_v2(&mut encoded)
        .expect("a header of two addresses of one family encodes");
    encoded
}

/// Returns `one` and `other` in one family: as they are where both are IPv4 or both IPv6 once
/// canonical, and otherwise both IPv6, an IPv4 address mapped.
fn same_family(one: SocketAddr, other: SocketAddr) -> (SocketAddr, SocketAddr) {
    let canonical =
        |address: SocketAddr| SocketAddr::new(address.ip().to_canonical(), address.port());
    let (one, other) = (canonical(one), canonical(other));
    if one.is_ipv4() == other.is_ipv4() {
        return (one, other);
    }
    let mapped = |address: SocketAddr| match address.ip() {
        IpAddr::V4(ip) => SocketAddr::new(IpAddr::V6(ip.to_ipv6_mapped()), address.port()),
        IpAddr::V6(_) => address,
    };
    (mapped(one), mapped(other))
}

/// Connects to `target` on `host`, and writes `header` to it where there is one: here, or through
/// `locket:edge` to the edge of another host.
///
/// # Errors
///
/// Returns the [`Refusal`] of this host's edge or of `host`'s: `reject` if the host serves no such
/// target, and `retry` if the target does not answer.
pub(crate) async fn open(host: &Name, target: Target, header: Option<Vec<u8>>) -> Result<Opened> {
    let served = state::served().ok_or(Refusal::Undeclared)?;
    if served.host == *host {
        return Ok(open_here(&served, target, header.as_deref()).await?);
    }
    let (writer, reader) = wit_stream::new::<u8>();
    let returned = peer::connect(host.to_string(), target, header, reader).await?;
    Ok(Opened::Carried(Duplex::new(returned, writer)))
}

/// Connects to `target` on this host, as `served` allows it, and writes `header` to it, where
/// there is one.
///
/// # Errors
///
/// Returns [`Refusal::Unforwarded`], [`Refusal::Unordering`] or [`Refusal::Inland`] for a target
/// `served` does not allow, [`Refusal::Unreached`] for one that does not answer, and
/// [`Refusal::Cut`] if the header cannot be written.
async fn open_here(
    served: &Served,
    target: Target,
    header: Option<&[u8]>,
) -> std::result::Result<Opened, Refusal> {
    match target {
        Target::Port(port) if served.forwards_to(port) => {
            let address = SocketAddr::from(([127, 0, 0, 1], port));
            let mut socket = Tcp::connect(address)
                .await
                .map_err(|code| Refusal::Unreached {
                    target: address.to_string(),
                    source: Box::new(code),
                })?;
            if let Some(header) = header {
                socket.write_all(header).await?;
                socket.flush().await?;
            }
            Ok(Opened::Socket(socket))
        }
        Target::Port(port) => Err(Refusal::Unforwarded(port)),
        Target::Challenge if served.orders() => Ok(Opened::Challenge),
        Target::Challenge => Err(Refusal::Unordering),
        Target::Internet((name, port)) if served.edge() => {
            let socket = crate::out::connect(&name, port).await;
            let socket = socket.map_err(|code| Refusal::Unreached {
                target: format!("{name}:{port}"),
                source: Box::new(code),
            })?;
            Ok(Opened::Socket(socket))
        }
        Target::Internet(..) => Err(Refusal::Inland),
    }
}

/// Joins `io` to `opened` until both directions end.
///
/// # Errors
///
/// Returns the first error of either side.
pub(crate) async fn join<T>(io: T, opened: Opened) -> io::Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    match opened {
        Opened::Socket(socket) => crate::io::splice(io, socket).await,
        Opened::Carried(carried) => crate::io::splice(io, carried).await,
        Opened::Challenge => crate::acme::respond(io).await,
    }
}

/// Accepts a connection that another host's edge carries here: `sent`, to `target` on `host`,
/// beginning with `header`. Returns the bytes the target sends back, which are copied as they
/// arrive.
///
/// # Errors
///
/// Returns [`Refusal::Elsewhere`] if `host` is not this host, [`Refusal::Busy`] if the edge
/// serves the most connections it serves at once, and the refusal of [`open_here`].
pub(crate) async fn accept(
    host: &str,
    target: Target,
    header: Option<Vec<u8>>,
    sent: StreamReader<u8>,
) -> std::result::Result<StreamReader<u8>, Refusal> {
    let served = state::served().ok_or(Refusal::Undeclared)?;
    if served.host.as_str() != host {
        return Err(Refusal::Elsewhere(host.to_owned()));
    }
    let count = match target {
        Target::Internet(..) => &OWN,
        Target::Port(_) | Target::Challenge => &PUBLIC,
    };
    let counted = count.one().ok_or(Refusal::Busy)?;
    let opened = open_here(&served, target, header.as_deref()).await?;
    let (writer, returned) = wit_stream::new::<u8>();
    wit_bindgen::spawn_local(async move {
        ended(
            "a carried connection",
            join(Duplex::new(sent, writer), opened).await,
        );
        drop(counted);
    });
    Ok(returned)
}

/// Writes how a connection, described by `what`, ended to standard error, unless it ended
/// complete or because its client or its target closed it, reset it or left it idle, as happens
/// to many connections from the internet.
pub(crate) fn ended(what: &str, ended: io::Result<()>) {
    let Err(error) = ended else {
        return;
    };
    let closed = matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::NotConnected
            | io::ErrorKind::TimedOut
    );
    if !closed {
        eprintln!("{what} failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use proxy_header::ParseConfig;

    use super::*;

    #[test]
    fn a_header_carries_the_client_the_name_and_the_tls_the_edge_ended() {
        let client: SocketAddr = "[::ffff:203.0.113.7]:50000".parse().expect("an address");
        let server: SocketAddr = "192.0.2.10:993".parse().expect("an address");
        let name = Hostname::from_static("mail.example.org");
        let encoded = header(client, server, Some(&name), Some("TLSv1.3"));
        let (parsed, length) =
            ProxyHeader::parse(&encoded, ParseConfig::default()).expect("a PROXY header");
        assert_eq!(length, encoded.len());
        let address = parsed.proxied_address().expect("an address");
        assert_eq!(
            address.source,
            "203.0.113.7:50000".parse().expect("an address")
        );
        assert_eq!(address.destination, server);
        let ssl = parsed.ssl().expect("the SSL TLV");
        assert!(ssl.client_ssl());
        assert_eq!(ssl.version(), Some("TLSv1.3"));
        assert_eq!(parsed.authority(), Some("mail.example.org"));
    }

    #[test]
    fn a_header_of_bytes_as_received_carries_no_tls() {
        let client: SocketAddr = "203.0.113.7:50000".parse().expect("an address");
        let server: SocketAddr = "[2001:db8::10]:25".parse().expect("an address");
        let encoded = header(client, server, None, None);
        let (parsed, _) =
            ProxyHeader::parse(&encoded, ParseConfig::default()).expect("a PROXY header");
        let address = parsed.proxied_address().expect("an address");
        assert_eq!(
            address.source,
            "[::ffff:203.0.113.7]:50000".parse().expect("an address")
        );
        assert!(parsed.ssl().is_none());
    }
}
