//! The public ports of an edge: each connection, routed by the table of the declaration served.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use locket::schema::declaration::Tls;
use locket::schema::edge::{Forwarded, HTTP, Port, Route};
use locket::schema::{Error, Hostname, Result};
use locket::tcp::{Listener, Tcp};
use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncWrite};
use wasip3::sockets::types::ErrorCode;

use crate::carry::{self, Target};
use crate::io::{Counted, within};
use crate::state;

/// The longest a connection to a named port takes to send its ClientHello.
const HELLO: Duration = Duration::from_secs(10);

/// Listens on `port` of every address of both families, a socket each, as WASI's IPv6 sockets
/// are IPv6 alone; a host without IPv6 listens on IPv4 alone. Each connection accepted is served as
/// a task of its own, for as long as the component runs.
///
/// # Errors
///
/// Returns the error of `wasi:sockets` if the port cannot be listened on over IPv4.
pub(crate) fn listen(port: u16) -> std::result::Result<(), ErrorCode> {
    accept(
        port,
        Listener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))?,
    );
    match Listener::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))) {
        Ok(listener) => accept(port, listener),
        Err(code) => eprintln!("not listening on port {port} over IPv6: {code}"),
    }
    Ok(())
}

/// Serves each connection `listener` accepts on `port` as a task of its own, for as long as the
/// component runs. A connection beyond the most the edge serves at once is closed.
fn accept(port: u16, mut listener: Listener) {
    wit_bindgen::spawn_local(async move {
        while let Some(connection) = listener.accept().await {
            let Some(counted) = Counted::new() else {
                continue;
            };
            wit_bindgen::spawn_local(async move {
                let _counted = counted;
                if let Err(error) = route(port, connection).await {
                    eprintln!("failed to serve a connection to port {port}: {error}");
                }
            });
        }
    });
}

/// Serves `connection`, accepted on `port`, as the table of the declaration served routes it.
///
/// A connection whose client fails, by sending no ClientHello or completing no handshake within
/// [`HELLO`] each, or by closing, ends quietly: the internet holds many such clients. A host that
/// is no edge serves no connection.
///
/// # Errors
///
/// Returns the error of a target that cannot be reached, which its host's operator may fix.
async fn route(port: u16, mut connection: Tcp) -> Result<()> {
    let (Ok(client), Ok(server)) = (connection.peer(), connection.local()) else {
        return Ok(());
    };
    if port == HTTP {
        drop(crate::web::redirect(connection).await);
        return Ok(());
    }
    let served = state::served().ok_or_else(|| Error::Retry("no declaration yet".into()))?;
    if !served.edge() {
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
    connection.unread(&hello.read);
    if hello.challenge() {
        let orderer = locket::schema::edge::orderer(&served.declaration).cloned();
        let orderer = orderer.ok_or_else(|| Error::Reject("the locket has no edge".into()))?;
        let opened = carry::open(&orderer, Target::Challenge, Vec::new()).await?;
        drop(carry::join(connection, opened).await);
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
        Route::Handler => {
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

/// Carries `io`, a connection from `client` to `server` for `name`, to the port of `forwarded`,
/// behind a PROXY header where the forward sends one ([`carry::header`]), with the version of the
/// TLS the edge ended, if it ended it.
///
/// # Errors
///
/// Returns the error of [`carry::open`]; the connection itself ends quietly.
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
    let header = if forward.proxy {
        carry::header(client, server, name, terminated)
    } else {
        Vec::new()
    };
    let opened = carry::open(&forwarded.host, Target::Port(forward.port), header).await?;
    drop(carry::join(io, opened).await);
    Ok(())
}

/// Ends the TLS of `connection` with the certified key of the hostname it names: for HTTP/1.1 if
/// `http`, and offering no protocol otherwise.
///
/// # Errors
///
/// Returns the handshake's error, which includes a hostname this host holds no certificate for.
async fn terminate(
    connection: Tcp,
    http: bool,
) -> std::io::Result<tokio_rustls::server::TlsStream<Tcp>> {
    static HTTP_CONFIG: OnceLock<Arc<ServerConfig>> = OnceLock::new();
    static PLAIN_CONFIG: OnceLock<Arc<ServerConfig>> = OnceLock::new();
    let config = |protocols: Vec<Vec<u8>>| {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("aws-lc-rs supports the default versions")
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(state::Certified));
        config.alpn_protocols = protocols;
        Arc::new(config)
    };
    let config = if http {
        HTTP_CONFIG.get_or_init(|| config(vec![b"http/1.1".to_vec()]))
    } else {
        PLAIN_CONFIG.get_or_init(|| config(Vec::new()))
    };
    tokio_rustls::TlsAcceptor::from(Arc::clone(config))
        .accept(connection)
        .await
}
