//! A connection carried to the host that serves it, through `locket:proxy`, or served here.
//!
//! The proxy that accepts it decides which port of which host it goes to. The proxy of that host checks the
//! port against its own declaration.

use std::io;
use std::net::{IpAddr, SocketAddr};

use crate::tcp::{Duplex, Tcp};
use locket::schema::{Hostname, Name, Result};
use proxy_header::{ProxiedAddress, ProxyHeader, SslInfo, Tlv};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use wit_bindgen::StreamReader;

use crate::bindings::locket::proxy::proxy as peer;
use crate::bindings::wit_stream;
use crate::io::PUBLIC;
use crate::refusal::Refusal;
use crate::state::{self, Served};

pub(crate) enum Opened {
    Socket(Tcp),
    /// The streams of a connection that another host's proxy serves.
    Carried(Duplex),
}

/// Returns the PROXY protocol version 2 header of a connection from `client` to `server`: with the server
/// name it asked for, if it did, and the version of the TLS that the proxy ended, if it did, as OpenSSL
/// names it (`TLSv1.3`).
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

/// Returns both addresses in one family: IPv4 if both are once canonical, and otherwise IPv6, an IPv4
/// address mapped.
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

/// Connects to `port` of `host`'s loopback address, here or through that host's proxy, and writes `header`
/// to it.
pub(crate) async fn open(host: &Name, port: u16, header: Option<Vec<u8>>) -> Result<Opened> {
    let served = state::served().ok_or(Refusal::Undeclared)?;
    if served.host == *host {
        return Ok(open_here(&served, port, header.as_deref()).await?);
    }
    let (writer, reader) = wit_stream::new::<u8>();
    let returned = peer::connect(host.to_string(), port, header, reader).await?;
    Ok(Opened::Carried(Duplex::new(returned, writer)))
}

/// Connects to `port` of this host's loopback address, if `served` forwards a hostname to it, and writes
/// `header` to it.
async fn open_here(
    served: &Served,
    port: u16,
    header: Option<&[u8]>,
) -> std::result::Result<Opened, Refusal> {
    if !served.forwards_to(port) {
        return Err(Refusal::Unforwarded(port));
    }
    let connected = Tcp::connect(SocketAddr::from(([127, 0, 0, 1], port))).await;
    let mut socket = connected.map_err(|source| Refusal::Unreached { port, source })?;
    if let Some(header) = header {
        socket.write_all(header).await?;
        socket.flush().await?;
    }
    Ok(Opened::Socket(socket))
}

/// Joins `io` to `opened` until both directions end.
pub(crate) async fn join<T>(io: T, opened: Opened) -> io::Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    match opened {
        Opened::Socket(socket) => crate::io::splice(io, socket).await,
        Opened::Carried(carried) => crate::io::splice(io, carried).await,
    }
}

/// Accepts a connection that another host's proxy carries here: `sent`, to `port`, beginning with `header`.
/// Returns the bytes that the port's service sends back.
pub(crate) async fn accept(
    host: &str,
    port: u16,
    header: Option<Vec<u8>>,
    sent: StreamReader<u8>,
) -> std::result::Result<StreamReader<u8>, Refusal> {
    let served = state::served().ok_or(Refusal::Undeclared)?;
    if served.host.as_str() != host {
        return Err(Refusal::Elsewhere(host.to_owned()));
    }
    let counted = PUBLIC.one().ok_or(Refusal::Busy)?;
    let opened = open_here(&served, port, header.as_deref()).await?;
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

/// Reports how a connection ended, unless one of its sides closed it, reset it or left it idle, as happens
/// to many from the internet.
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
    fn a_header_has_addresses_of_one_family_the_name_and_the_tls_that_was_ended() {
        let client = "203.0.113.7:50000".parse().expect("an address");
        let server = "[2001:db8::10]:993".parse().expect("an address");
        let name = Hostname::from_static("mail.example.org");
        let encoded = header(client, server, Some(&name), Some("TLSv1.3"));
        let parsed = ProxyHeader::parse(&encoded, ParseConfig::default());
        let (parsed, length) = parsed.expect("a PROXY header");
        assert_eq!(length, encoded.len());
        let address = parsed.proxied_address().expect("an address");
        let mapped = "[::ffff:203.0.113.7]:50000".parse().expect("an address");
        assert_eq!((address.source, address.destination), (mapped, server));
        assert_eq!(parsed.authority(), Some("mail.example.org"));
        let ssl = parsed.ssl().expect("the SSL TLV");
        assert_eq!(ssl.version(), Some("TLSv1.3"));
    }
}
