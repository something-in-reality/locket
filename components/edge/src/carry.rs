//! A connection carried to the host that serves it, through `locket:edge`, or served here.
//!
//! The edge that accepts a connection decides where it goes ([`Target`]) and which PROXY protocol
//! header it begins with ([`header`]); the edge of the target's host checks the target against
//! its own declaration (`accept`): a port must be one its host's hostnames are forwarded to, the
//! challenge needs this host to be the orderer, and the internet needs it to be an edge.

use std::io;
use std::net::{IpAddr, SocketAddr};

use crate::tcp::{Duplex, Tcp};
use locket::schema::{Error, Hostname, Name, Result};
use proxy_header::{ProxiedAddress, ProxyHeader, SslInfo, Tlv};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use wit_bindgen::StreamReader;

use crate::bindings::locket::edge::edge as peer;
use crate::bindings::wit_stream;
use crate::state::{self, Served};

/// Where a carried connection goes on the host that serves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A port of the host's loopback address that a hostname of the host is forwarded to.
    Port(u16),
    /// The responder of the ACME challenges in progress, on the orderer.
    Challenge,
    /// A host on the internet, by name or address, and its port, from an edge.
    Internet(String, u16),
}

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
pub fn header(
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
/// Returns [`Error::Reject`] if the host serves no such target, and [`Error::Retry`] if the target
/// does not answer.
pub(crate) async fn open(host: &Name, target: Target, header: Option<Vec<u8>>) -> Result<Opened> {
    let served = state::served().ok_or_else(|| Error::Retry("no declaration yet".into()))?;
    if served.host.as_ref() == Some(host) {
        return open_here(&served, target, header.as_deref()).await;
    }
    let (writer, reader) = wit_stream::new::<u8>();
    let target = match target {
        Target::Port(port) => peer::Target::Port(port),
        Target::Challenge => peer::Target::Challenge,
        Target::Internet(name, port) => peer::Target::Internet((name, port)),
    };
    let returned = peer::connect(host.to_string(), target, header, reader).await?;
    Ok(Opened::Carried(Duplex::new(returned, writer)))
}

/// Connects to `target` on this host, as `served` allows it, and writes `header` to it, where
/// there is one.
async fn open_here(served: &Served, target: Target, header: Option<&[u8]>) -> Result<Opened> {
    let refused = |reason: String| Err(Error::Reject(reason));
    match target {
        Target::Port(port) if served.forwards_to(port) => {
            let address = SocketAddr::from(([127, 0, 0, 1], port));
            let mut socket = Tcp::connect(address)
                .await
                .map_err(|code| Error::Retry(format!("failed to connect to {address}: {code}")))?;
            if let Some(header) = header {
                socket.write_all(header).await.map_err(failed)?;
                socket.flush().await.map_err(failed)?;
            }
            Ok(Opened::Socket(socket))
        }
        Target::Port(port) => refused(format!("no hostname of this host is forwarded to {port}")),
        Target::Challenge if served.orders() => Ok(Opened::Challenge),
        Target::Challenge => refused("this host orders no certificate".into()),
        Target::Internet(name, port) if served.edge() => {
            let socket = crate::out::connect(&name, port).await.map_err(|code| {
                Error::Retry(format!("failed to connect to {name}:{port}: {code:?}"))
            })?;
            Ok(Opened::Socket(socket))
        }
        Target::Internet(..) => refused("this host is no edge".into()),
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
/// Returns [`Error::Reject`] if `host` is not this host or this host serves no such target, and
/// [`Error::Retry`] if the target does not answer.
pub(crate) async fn accept(
    host: &str,
    target: Target,
    header: Option<Vec<u8>>,
    sent: StreamReader<u8>,
) -> Result<StreamReader<u8>> {
    let served = state::served().ok_or_else(|| Error::Retry("no declaration yet".into()))?;
    if served.host.as_ref().is_none_or(|here| here != host) {
        return Err(Error::Reject(format!("this is not the edge of `{host}`")));
    }
    let opened = open_here(&served, target, header.as_deref()).await?;
    let (writer, returned) = wit_stream::new::<u8>();
    // A connection that ends with an error is one its client or its target reset.
    wit_bindgen::spawn_local(async move { drop(join(Duplex::new(sent, writer), opened).await) });
    Ok(returned)
}

/// Returns the error of a connection that failed with `error`.
fn failed(error: io::Error) -> Error {
    Error::Retry(error.to_string())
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
