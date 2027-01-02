//! The ports of a host.

use std::{
    future::pending,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};

use locket_net::RELAY;
use rustls_acme::AcmeConfig;
use socket2::{SockRef, TcpKeepalive};
use tokio::{
    net::{TcpListener, TcpSocket},
    task::JoinSet,
    time::sleep,
};

use crate::{Web, connection::serve, proxy::Visitor};

/// The number of connections of visitors at a time, which is enough for some hundred players of a
/// game with a WebSocket and a few connections of the browser each. The log is in this process, and
/// would have neither files nor memory left without a limit.
pub(crate) const VISITORS: usize = 1024;

/// Finds the visitors that are gone: the system asks one that has sent nothing for 60 s whether it is
/// there, and ends the connection if there is no answer.
const KEEPALIVE: TcpKeepalive = TcpKeepalive::new().with_time(Duration::from_secs(60));

/// Returns a listener. The one at all addresses can be beside the one at the loopback address, which
/// receives what is sent to that address.
///
/// A child process has a copy of each listener until its program begins, so the port of one that is
/// closed can still be in use. This does not prevent another one either.
pub(crate) async fn bind((address, port): (IpAddr, u16)) -> io::Result<TcpListener> {
    let socket = if address.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
    socket.set_reuseaddr(true)?;
    socket.set_reuseport(true)?;
    socket.bind((address, port).into())?;
    socket.listen(1024)
}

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
    /// Serves HTTP at the loopback address. While the host is public, it also serves HTTP and HTTPS at
    /// all addresses, orders certificates, and runs a relay. It does not return.
    ///
    /// `bind` returns a listener at an address and a port.
    pub(crate) async fn listen<B: Future<Output = io::Result<TcpListener>>>(
        self: &Arc<Self>,
        bind: impl Fn((IpAddr, u16)) -> B,
        order: impl Fn(&str) -> AcmeConfig<io::Error>,
    ) {
        let all = Ipv6Addr::UNSPECIFIED.into();
        let bind = &bind;
        let at = |address: IpAddr, port| {
            let listener = until(port, move || bind((address, port)));
            async move { self.accept(listener.await, port == 443).await }
        };
        let relay = || async {
            let _relay =
                until(RELAY, || async { self.relay(bind((all, RELAY)).await?).await }).await;
            pending::<()>().await;
        };
        let public = async {
            let mut state = self.state.clone();
            while state.wait_for(|state| self.is_public(state)).await.is_ok() {
                tokio::select! {
                    _ = async { tokio::join!(at(all, 80), at(all, 443), relay()) } => {}
                    _ = state.wait_for(|state| !self.is_public(state)) => {}
                }
            }
        };
        let programs = at(Ipv4Addr::LOCALHOST.into(), 80);
        tokio::join!(programs, public, self.keep_certificates(order));
    }

    /// Serves the visitors of a listener. Their connections end when the future is dropped.
    async fn accept(self: &Arc<Self>, listener: TcpListener, is_secure: bool) {
        let mut connections = JoinSet::new();
        loop {
            // r[proxy.limit]
            let permit = self.visitors.clone().acquire_owned().await;
            // A visitor can cause an error, and so can a lack of file descriptors.
            let Ok((stream, address)) = listener.accept().await else {
                sleep(Duration::from_secs(1)).await;
                continue;
            };
            while connections.try_join_next().is_some() {}
            let web = self.clone();
            connections.spawn(async move {
                let _permit = permit;
                let visitor = Visitor { address: address.ip().to_canonical(), is_secure };
                let _ = stream.set_nodelay(true);
                let _ = SockRef::from(&stream).set_tcp_keepalive(&KEEPALIVE);
                let served = if is_secure {
                    web.serve_tls(stream, Some(visitor)).await
                } else {
                    serve(stream, |request| web.answer(request, visitor)).await
                };
                if let Err(error) = served {
                    tracing::debug!("the connection of a visitor ended: {error}");
                }
            });
        }
    }
}
