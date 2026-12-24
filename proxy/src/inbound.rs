//! The public ports of the proxy: each connection, routed by the table of the declaration served.

use std::io::Cursor;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use locket::schema::declaration::Tls;
use locket::schema::proxy::{Forwarded, HTTP, Port, Route};
use locket::schema::{Hostname, Result};
use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, join};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use wasip3::sockets::types::ErrorCode;

use crate::carry;
use crate::io::{PUBLIC, within};
use crate::refusal::Refusal;
use crate::state;
use crate::tcp::{self, Connection};

/// The longest that a connection to a named port takes to send its ClientHello, and then to end its
/// handshake.
const HELLO: Duration = Duration::from_secs(10);

/// Listens on `port` of every address of both families, a socket each, as WASI's IPv6 sockets are IPv6
/// alone. A host without IPv6 listens on IPv4 alone.
pub(crate) fn listen(port: u16) -> std::result::Result<(), ErrorCode> {
    let listen = |address| {
        tcp::listen(
            address,
            &PUBLIC,
            move |connection, client, server| async move {
                if let Err(error) = route(port, connection, client, server).await {
                    eprintln!("failed to serve a connection to port {port}: {error}");
                }
            },
        )
    };
    listen(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))?;
    if let Err(code) = listen(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))) {
        eprintln!("not listening on port {port} over IPv6: {code}");
    }
    Ok(())
}

/// Serves `connection` from `client` to `server`, accepted on `port`. One whose client fails ends quietly:
/// the internet holds many such clients.
async fn route(
    port: u16,
    mut connection: Connection,
    client: SocketAddr,
    server: SocketAddr,
) -> Result<()> {
    let served = state::served().ok_or(Refusal::Undeclared)?;
    if !served.proxy() {
        return Ok(());
    }
    if port == HTTP {
        drop(crate::web::redirect(connection).await);
        return Ok(());
    }
    let names = match served.table.ports.get(&port) {
        None => return Ok(()),
        Some(Port::Raw(_, forwarded)) => {
            return forward(connection, forwarded, client, server, None, None).await;
        }
        Some(Port::Named(names)) => names,
    };
    let Some(Ok(hello)) = within(HELLO, crate::hello::read(&mut connection)).await else {
        return Ok(());
    };
    let challenge = hello.challenge();
    let (received, sent) = connection.into_inner();
    let connection = join(Cursor::new(hello.read).chain(received), sent);
    if challenge {
        carry::ended(
            "a challenge's connection",
            crate::acme::respond(connection).await,
        );
        return Ok(());
    }
    let Some((name, route)) = hello
        .name
        .as_ref()
        .and_then(|name| names.get_key_value(name))
    else {
        return Ok(());
    };
    match route {
        Route::App => {
            if let Some(Ok(tls)) = within(HELLO, terminate(connection, true)).await {
                drop(crate::web::serve(tls, name.clone(), client).await);
            }
            Ok(())
        }
        Route::Forward(forwarded) if forwarded.forward.tls == Tls::Terminate => {
            let Some(Ok(tls)) = within(HELLO, terminate(connection, false)).await else {
                return Ok(());
            };
            let version = match tls.get_ref().1.protocol_version() {
                Some(rustls::ProtocolVersion::TLSv1_2) => "TLSv1.2",
                _ => "TLSv1.3",
            };
            forward(tls, forwarded, client, server, Some(name), Some(version)).await
        }
        Route::Forward(forwarded) => {
            forward(connection, forwarded, client, server, Some(name), None).await
        }
    }
}

/// Carries `io`, a connection from `client` to `server` for `name`, to the port of `forwarded`.
/// `terminated` is the version of the TLS that the proxy ended, if it did.
async fn forward<T>(
    io: T,
    forwarded: &Forwarded,
    client: SocketAddr,
    server: SocketAddr,
    name: Option<&Hostname>,
    terminated: Option<&'static str>,
) -> Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let forward = forwarded.forward;
    let header = (forward.proxy).then(|| carry::header(client, server, name, terminated));
    let opened = carry::open(&forwarded.host, forward.port, header).await?;
    carry::ended("a forwarded connection", carry::join(io, opened).await);
    Ok(())
}

/// Ends the TLS of `connection` with the key of the hostname it names: for HTTP/1.1 if `http`, and offering
/// no protocol otherwise.
async fn terminate<T>(connection: T, http: bool) -> std::io::Result<TlsStream<T>>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    static HTTP_CONFIG: OnceLock<Arc<ServerConfig>> = OnceLock::new();
    static PLAIN_CONFIG: OnceLock<Arc<ServerConfig>> = OnceLock::new();
    let config = |protocols| state::server(state::Certified, protocols);
    let config = if http {
        HTTP_CONFIG.get_or_init(|| config(vec![b"http/1.1".to_vec()]))
    } else {
        PLAIN_CONFIG.get_or_init(|| config(Vec::new()))
    };
    TlsAcceptor::from(Arc::clone(config))
        .accept(connection)
        .await
}
