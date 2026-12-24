//! What a host's own software serves through the proxy: a mail server's ports, on the host that
//! faces the internet or on another.

use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use proxy_header::{ParseConfig, ProxyHeader};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConnection;

use crate::days::live;
use crate::files::{CLOUD, Files, Port, VM};
use crate::guarantees::Broken;
use crate::life::{LONG, Life};
use crate::stories::{deploys, must};
use crate::world::BREAK;

/// The hostname of the mail server.
const MAIL: &str = "mail.example.org";

/// Another hostname of its, on one of the same ports.
const IMAP: &str = "imap.example.org";

/// A public port: its hostname, its number, the port of the host that it leads to, where TLS ends, and
/// whether the client's address comes first.
pub(crate) type Leads = (&'static str, u16, u16, &'static str, bool);

/// The port at which other mail servers bring mail.
pub(crate) const SMTP: Leads = (MAIL, 25, 10025, "raw", true);

/// The port at which a person reads mail, whose TLS the proxy ends.
const IMAPS: Leads = (MAIL, 993, 10993, "terminate", true);

const PORTS: [Leads; 5] = [
    SMTP,
    (MAIL, 587, 10587, "raw", false),
    IMAPS,
    (MAIL, 8443, 18443, "passthrough", true),
    (IMAP, 8443, 28443, "passthrough", false),
];

const PATIENCE: Duration = Duration::from_secs(20);

/// Returns what the modules of `host` serve where it has the mail server.
pub(crate) fn mail(host: &str) -> BTreeMap<(String, u16), Port> {
    let ports = PORTS.map(|(hostname, public, to, tls, proxy)| {
        let port = Port {
            host: host.to_owned(),
            to,
            tls: tls.to_owned(),
            proxy,
        };
        ((hostname.to_owned(), public), port)
    });
    ports.into()
}

/// Checks that each public port of the files leads to its host's, that no other of the mail server's
/// is open, and that the mail server's host has its certificate.
pub(crate) async fn lead(life: &Life) -> Result<(), String> {
    let ports = life.world.files().ports;
    for (hostname, public, to, tls, proxy) in PORTS {
        let port = ports.get(&(hostname.to_owned(), public));
        if port.is_some() {
            let led = leads(life, (hostname, public, to, tls, proxy), LONG).await;
            led.map_err(|broken| broken.why)?;
        } else if life.world.connect(hostname, public).is_ok() {
            return Err(format!(
                "no file declares the port {public} of `{hostname}`"
            ));
        }
    }
    if let Some(port) = ports.get(&(MAIL.to_owned(), 993)) {
        let has = async || life.world.certificate(&port.host, MAIL).map(drop);
        let has = life.until(LONG, has).await;
        has.ok_or_else(|| format!("`{}` has no certificate of `{MAIL}`", port.host))?;
        // A name that nobody serves gets nothing, and what is sent for it reaches no one.
        let other = life
            .world
            .connect(MAIL, 8443)
            .map_err(|error| error.to_string())?;
        let other = answered(other.io, &hello(life, "other.example.org"), false).await;
        if other.is_ok() {
            return Err(format!("another name is carried to {other:?}"));
        }
    }
    Ok(())
}

/// Runs the mail server on `host`.
pub(crate) fn serve(life: &Life, host: &str) {
    for (_, _, to, _, _) in PORTS {
        life.world.serve(host, to);
    }
}

/// Sends `sent` on `io`, and reads which port of the host answered, what comes before what was sent if
/// `proxy`, and what was sent.
async fn answered(
    mut io: impl AsyncRead + AsyncWrite + Unpin,
    sent: &[u8],
    proxy: bool,
) -> io::Result<(u16, Option<ProxyHeader<'static>>)> {
    io.write_all(sent).await?;
    io.flush().await?;
    let port = io.read_u16().await?;
    let header = if proxy {
        let mut header = vec![0; 16];
        io.read_exact(&mut header).await?;
        let mut rest = vec![0; usize::from(u16::from_be_bytes([header[14], header[15]]))];
        io.read_exact(&mut rest).await?;
        header.extend(rest);
        let read = ProxyHeader::parse(&header, ParseConfig::default());
        let (header, _) = read.map_err(io::Error::other)?;
        Some(header.into_owned())
    } else {
        None
    };
    let mut back = vec![0; sent.len()];
    io.read_exact(&mut back).await?;
    if back != sent {
        return Err(io::Error::other(format!("{back:?} arrived of {sent:?}")));
    }
    Ok((port, header))
}

/// Returns the first bytes that a client of TLS sends to ask for `hostname`.
fn hello(life: &Life, hostname: &str) -> Vec<u8> {
    let name = hostname.to_owned().try_into().expect("a hostname");
    let client = ClientConnection::new(Arc::new(life.world.trusts()), name);
    let mut hello = Vec::new();
    let written = client.expect("a client").write_tls(&mut hello);
    written.expect("a hello is written");
    hello
}

/// Uses `port` of `hostname`, whose TLS ends as `tls` says, as a client on the internet. Checks that
/// the bytes come to the host's port `to` whole, with the client's address first if `proxy`.
async fn uses(life: &Life, (hostname, port, to, tls, proxy): Leads) -> io::Result<()> {
    let connection = life.world.connect(hostname, port)?;
    let (from, at) = (connection.local, connection.peer);
    let (answered, header) = match tls {
        "terminate" => {
            let name = hostname.to_owned().try_into().expect("a hostname");
            let connector = TlsConnector::from(Arc::new(life.world.trusts()));
            let stream = connector.connect(name, connection.io).await?;
            answered(stream, b"a1 CAPABILITY\r\n", proxy).await?
        }
        "passthrough" => answered(connection.io, &hello(life, hostname), proxy).await?,
        _ => answered(connection.io, b"EHLO client\r\n", proxy).await?,
    };
    let wrong = |what: String| Err(io::Error::other(what));
    if answered != to {
        return wrong(format!("the host's port {answered} answers, not {to}"));
    }
    let Some(header) = header else {
        return Ok(());
    };
    let canonical = |at: SocketAddr| SocketAddr::new(at.ip().to_canonical(), at.port());
    let said = header.proxied_address();
    let said = said.map(|said| (canonical(said.source), canonical(said.destination)));
    if said != Some((canonical(from), canonical(at))) {
        return wrong(format!(
            "it is told {said:?} of a client at {from} that asked {at}"
        ));
    }
    let ended = header.ssl().is_some_and(|ssl| ssl.client_ssl());
    if ended != (tls == "terminate") {
        return wrong(format!("it is told that TLS ended before it: {ended}"));
    }
    Ok(())
}

/// Checks that a client on the internet can use `port` within `limit`.
pub(crate) async fn leads(life: &Life, port: Leads, limit: Duration) -> Result<(), Broken> {
    let mut last = None;
    let used = life.until(limit, async || {
        let used = tokio::time::timeout(PATIENCE, uses(life, port)).await;
        last = Some(used.map_err(io::Error::from).flatten());
        matches!(last, Some(Ok(()))).then_some(())
    });
    let used = used.await;
    used.ok_or_else(|| Broken {
        guarantee: "a_hosts_port_is_reached_from_the_internet",
        why: format!("{port:?} is not in {limit:?}: {last:?}"),
    })
}

/// Sends `sent` to the mail server as a client on the internet whose TLS the proxy ends, and then
/// the end of the connection. Returns what it sends back, and how that ends.
async fn sent_back(life: &Life, sent: &[u8]) -> io::Result<(Vec<u8>, io::Result<()>)> {
    let connection = life.world.connect(MAIL, 993)?;
    let name = MAIL.to_owned().try_into().expect("a hostname");
    let connector = TlsConnector::from(Arc::new(life.world.trusts()));
    let mut stream = connector.connect(name, connection.io).await?;
    stream.write_all(sent).await?;
    stream.shutdown().await?;
    let mut back = Vec::new();
    let read = stream.read_to_end(&mut back).await;
    Ok((back, read.map(drop)))
}

#[test]
fn an_answer_that_is_cut_short_does_not_look_whole_from_the_internet() {
    for host in [CLOUD, VM] {
        let files = Files {
            ports: mail(host),
            ..Files::default()
        };
        live(files, async |life| {
            let guarantee = "an_answer_that_is_cut_short_does_not_look_whole_from_the_internet";
            serve(life, host);
            deploys(life, 0).await?;
            leads(life, IMAPS, LONG).await?;
            let whole = sent_back(life, b"an answer").await;
            let ends = matches!(&whole, Ok((back, Ok(()))) if back.ends_with(b"an answer"));
            must(ends, guarantee, whole)?;
            let half = [&b"half"[..], BREAK].concat();
            let cut = sent_back(life, &half).await;
            // TLS says that a connection is whole, by its `close_notify`.
            let told = |error: &io::Error| error.kind() == io::ErrorKind::UnexpectedEof;
            let tells = matches!(&cut, Ok((_, Err(error))) if told(error));
            must(tells, guarantee, cut)?;
            Ok(())
        });
    }
}
