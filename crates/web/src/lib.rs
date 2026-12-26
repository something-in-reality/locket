//! Answers web requests with the apps of a locket.
//!
//! A [`Web`] serves HTTP to the programs of its host, and HTTPS to everyone if the host is
//! public. It passes a request to the app with the longest matching address, on this host or, over
//! iroh, on another host of the locket. A public host is also a relay for the locket. What it does follows from the current events of the log.
//!
//! # Examples
//!
//! ```no_run
//! use bytes::Bytes;
//! use http::{Request, Response};
//! use iroh::protocol::Router;
//! use locket_core::{AppName, Credential, Log};
//! use locket_net::Net;
//! use locket_web::Web;
//!
//! async fn run(net: &Net, credential: &Credential, log: impl Log) -> std::io::Result<()> {
//!     let web = Web::default();
//!     let router = Router::builder(net.endpoint().clone());
//!     let _router = router.accept(locket_web::ALPN, web.clone()).spawn();
//!     let respond = async |app: AppName, _: Request<Bytes>| {
//!         Some(Response::new(format!("I am {app}").into()))
//!     };
//!     web.serve(net, credential, log, move |app, request| respond(app, request)).await
//! }
//! ```

mod certificates;
mod proxy;
mod relay;
mod state;
#[cfg(test)]
mod tests;

use std::{io, sync::Arc};

use bytes::Bytes;
use derive_more::Debug;
use futures::{FutureExt, future::BoxFuture, future::join_all};
use http::{Request, Response};
use iroh::{
    Endpoint, Watcher,
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
    unstable_net_report::NetReport,
};
use iroh_util::connection_pool::ConnectionPool;
use locket_core::{Address, AppName, Batch, Credential, Log};
use locket_net::Net;
use tokio::sync::{Semaphore, SetOnce, watch};
use tokio_rustls::TlsAcceptor;

use crate::{certificates::Orders, state::State};

/// The ALPN protocol of web requests between hosts: HTTP/1.1, with one request on each stream.
pub const ALPN: &[u8] = b"locket/http/1";

/// The web requests to a host, from its visitors and from the other hosts of the locket.
///
/// It is the handler of the protocol [`ALPN`]. The requests of other hosts wait until
/// [`serve`](Self::serve) has read the log. Clones share the requests.
#[derive(Clone, Debug, Default)]
pub struct Web(#[debug(skip)] Arc<SetOnce<Arc<Site>>>);

/// The port of the relay.
const RELAY: u16 = 3340;

/// Answers a request with an app of this host, or returns `None` if it does not run.
type Respond = Box<
    dyn Fn(AppName, Request<Bytes>) -> BoxFuture<'static, Option<Response<Bytes>>> + Send + Sync,
>;

/// A host that answers web requests.
struct Site {
    credential: Credential,
    /// The connections to other hosts.
    pool: ConnectionPool,
    state: watch::Sender<State>,
    orders: watch::Sender<Orders>,
    tls: TlsAcceptor,
    /// The connections of visitors that can still be accepted.
    visitors: Arc<Semaphore>,
    respond: Respond,
}

impl Web {
    /// Answers the requests as the configuration in `log` declares, and publishes the addresses of
    /// this host while it is public.
    ///
    /// `respond` answers with an app that the configuration declares for this host, or returns
    /// `None` if the app does not run. The futures of `log` are ready when what they return is
    /// durable.
    ///
    /// # Errors
    ///
    /// Returns an error if a port can't be bound.
    pub async fn serve<F>(
        self,
        net: &Net,
        credential: &Credential,
        log: impl Log,
        respond: impl Fn(AppName, Request<Bytes>) -> F + Send + Sync + 'static,
    ) -> io::Result<()>
    where
        F: Future<Output = Option<Response<Bytes>>> + Send + 'static,
    {
        let orders = watch::Sender::default();
        let site = Arc::new(Site {
            credential: credential.clone(),
            pool: ConnectionPool::new(net.endpoint().clone(), ALPN, proxy::pool()),
            tls: certificates::tls(orders.subscribe()),
            orders,
            state: watch::Sender::new(State::read(credential, &log).await),
            visitors: Arc::new(Semaphore::new(proxy::VISITORS)),
            respond: Box::new(move |app, request| respond(app, request).boxed()),
        });
        let _ = self.0.set(site.clone());
        tokio::select! {
            result = site.listen([80, 443, RELAY], certificates::lets_encrypt) => result,
            () = site.follow(net, &log) => Ok(()),
            () = site.publish_address(net.endpoint(), &log) => Ok(()),
        }
    }
}

impl ProtocolHandler for Web {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        self.0.wait().await.serve_host(connection).await;
        Ok(())
    }
}

impl Site {
    /// Keeps the state equal to the log, and uses the relays that it names.
    async fn follow(&self, net: &Net, log: &impl Log) {
        let mut position = self.state.borrow().position;
        loop {
            let relays = relay::relays(&self.state.borrow(), RELAY);
            join_all(relays.into_iter().map(|url| net.use_relay(url))).await;
            let page = log.read(&State::keys(), Some(position)).await;
            position = page.position;
            self.state.send_modify(|state| state.apply(&self.credential, &page));
        }
    }

    /// Returns whether the host accepts connections from outside the locket.
    fn is_public(&self, state: &State) -> bool {
        state.public.contains(&self.credential.name)
    }

    /// Publishes the addresses of this host as iroh determines them, while it is public or there is
    /// no configuration.
    async fn publish_address(&self, endpoint: &Endpoint, log: &impl Log) {
        let (mut state, mut reports) = (self.state.subscribe(), endpoint.net_report());
        let host = &self.credential.name;
        loop {
            // A report without either address says that there is no connection at present.
            let address = reports.get().filter(NetReport::has_udp).map(|report| Address {
                ipv4: report.global_v4.map(|it| it.ip().to_string()),
                ipv6: report.global_v6.map(|it| it.ip().to_string()),
            });
            let batch = {
                let state = state.borrow_and_update();
                let is_new = address.is_some() && address.as_ref() != state.addresses.get(host);
                let mut batch = Batch::after(state.position);
                // Before the first configuration, `locket deploy` makes the DNS records with it.
                if (self.is_public(&state) || state.hosts.is_empty()) && is_new {
                    batch.publish(host, address.as_ref());
                }
                batch
            };
            if !batch.events.is_empty() {
                // After a conflict, the state changes.
                let _ = log.append(batch).await;
            }
            tokio::select! {
                _ = reports.updated() => {}
                _ = state.changed() => {}
            }
        }
    }
}
