//! The ports of a host.

use std::{
    future::pending,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use locket_net::RELAY;
use rustls_acme::AcmeConfig;
use socket2::{SockRef, TcpKeepalive};
use tokio::{
    net::{TcpListener, TcpStream},
    time::sleep,
};

use crate::{
    Web,
    connection::{Ended, serve},
    proxy::Visitor,
};

/// The number of connections of visitors at a time, which is enough for some hundred players of a
/// game with a WebSocket and a few connections of the browser each. The log is in this process, and
/// would have neither files nor memory left without a limit.
pub(crate) const VISITORS: usize = 1024;

/// Finds the visitors that are gone: the system asks one that has sent nothing for 60 s whether it is
/// there, again every 10 s, and ends the connection if it does not answer 8 (macOS) or 9 times.
const KEEPALIVE: TcpKeepalive =
    TcpKeepalive::new().with_time(Duration::from_secs(60)).with_interval(Duration::from_secs(10));

/// Tries to listen at a port until it succeeds. Another program can have the port.
async fn until<T, F: Future<Output = io::Result<T>>>(port: u16, attempt: impl Fn() -> F) -> T {
    loop {
        match attempt().await {
            Ok(listener) => return listener,
            Err(error) => tracing::error!("nothing is answered at port {port}: {error}"),
        }
        sleep(Duration::from_secs(5)).await;
    }
}

impl Web {
    // r[address.public]
    /// Serves HTTP at the loopback address. A public host serves HTTP and HTTPS at all addresses,
    /// orders certificates, and runs a relay. It does not return.
    ///
    /// `bind` returns a listener at an address and a port.
    pub(crate) async fn listen<B: Future<Output = io::Result<TcpListener>>>(
        self: &Arc<Self>,
        bind: impl Fn((IpAddr, u16)) -> B,
        order: impl Fn(&str) -> AcmeConfig<io::Error>,
    ) {
        let bind = &bind;
        let at = |address: IpAddr, port| {
            let listener = until(port, move || bind((address, port)));
            async move { self.accept(listener.await, port == 443).await }
        };
        if !self.is_public {
            return at(Ipv4Addr::LOCALHOST.into(), 80).await;
        }
        let all = Ipv6Addr::UNSPECIFIED.into();
        let relay = async {
            let _relay =
                until(RELAY, || async { self.relay(bind((all, RELAY)).await?).await }).await;
            pending::<()>().await;
        };
        tokio::join!(at(all, 80), at(all, 443), relay, self.keep_certificates(order));
    }

    /// Serves the visitors of a listener.
    async fn accept(self: &Arc<Self>, listener: TcpListener, is_secure: bool) {
        loop {
            // r[proxy.limit]
            let permit = self.visitors.clone().acquire_owned().await;
            // A visitor can cause an error, and so can a lack of file descriptors.
            let Ok((stream, address)) = listener.accept().await else {
                sleep(Duration::from_secs(1)).await;
                continue;
            };
            let web = self.clone();
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(error) = web.serve_visitor(stream, address, is_secure).await {
                    tracing::debug!("the connection of a visitor ended: {error}");
                }
            });
        }
    }

    async fn serve_visitor(
        &self,
        stream: TcpStream,
        address: SocketAddr,
        is_secure: bool,
    ) -> Result<(), Ended> {
        stream.set_nodelay(true)?;
        SockRef::from(&stream).set_tcp_keepalive(&KEEPALIVE)?;
        let canonical = |it: SocketAddr| SocketAddr::new(it.ip().to_canonical(), it.port());
        let (address, local) = (canonical(address), canonical(stream.local_addr()?));
        let visitor = Visitor { address, local, is_secure };
        if is_secure {
            self.serve_tls(stream, Some(visitor)).await
        } else {
            serve(stream, |request| self.answer(request, visitor)).await
        }
    }
}
