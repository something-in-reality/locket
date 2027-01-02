//! Answers web requests with the apps of a locket.
//!
//! A [`Web`] serves HTTP to the programs of its host, and HTTPS to everyone if the host is public.
//! It passes a request to the app with the longest matching address, on this host or, by a stream
//! of the [`Net`], on another host of the locket. A public host is also a relay for the locket. What
//! it does follows from the [`State`] of the hosts.
//!
//! # Examples
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use bytes::Bytes;
//! use http::{Request, Response};
//! use locket_core::{AppName, Credential, Log};
//! use locket_net::Net;
//! use locket_web::Web;
//!
//! async fn run(net: &Net, credential: Credential, log: &impl Log) {
//!     let respond = async |app: AppName, _: Request<Bytes>| {
//!         Some(Response::new(format!("I am {app}").into()))
//!     };
//!     let web = Web::new(net, credential, false, move |app, request| respond(app, request)).await;
//!     Arc::new(web).serve(log).await;
//! }
//! ```

mod connection;
mod listen;
mod proxy;
mod relay;
#[cfg(test)]
mod tests;
mod tls;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use bytes::Bytes;
use derive_more::Debug;
use futures::{FutureExt, future::BoxFuture};
use http::{Request, Response};
use iroh::{Watcher, unstable_net_report::NetReport};
use locket_core::{Address, AppName, Credential, Log, Target, publish};
use locket_net::{Net, Protocol, State, Stream};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
};

use crate::tls::Certificate;

/// Answers a request with an app of this host, or returns `None` if it does not run.
type Respond = Box<
    dyn Fn(AppName, Request<Bytes>) -> BoxFuture<'static, Option<Response<Bytes>>> + Send + Sync,
>;

/// The web requests to a host, from its visitors and from the other hosts of the locket.
#[derive(Debug)]
#[debug("Web")]
pub struct Web {
    credential: Credential,
    net: Net,
    /// Whether the host accepts connections from outside the locket.
    is_public: bool,
    state: watch::Receiver<State>,
    /// The certificates by their names.
    certificates: watch::Sender<BTreeMap<String, Certificate>>,
    /// The connections of visitors that can still be accepted.
    visitors: Arc<Semaphore>,
    /// The bytes in memory that bodies of requests to apps can still take.
    bodies: Semaphore,
    respond: Respond,
}

impl Web {
    /// Returns the web requests to the host with this credential, once `net` has the state of the
    /// hosts.
    ///
    /// A host that `is_public` accepts connections from outside the locket.
    ///
    /// `respond` answers with an app that the configuration declares for this host, or returns
    /// `None` if the app does not run.
    pub async fn new<F>(
        net: &Net,
        credential: Credential,
        is_public: bool,
        respond: impl Fn(AppName, Request<Bytes>) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Option<Response<Bytes>>> + Send + 'static,
    {
        Self {
            credential,
            net: net.clone(),
            is_public,
            state: net.state().await,
            certificates: watch::Sender::default(),
            visitors: Arc::new(Semaphore::new(listen::VISITORS)),
            bodies: Semaphore::new(proxy::BODIES),
            respond: Box::new(move |app, request| respond(app, request).boxed()),
        }
    }

    /// Answers visitors as the configuration declares, and publishes the addresses of this host
    /// while others need them. Does not return.
    pub async fn serve(self: Arc<Self>, log: &impl Log) {
        let listen = self.listen(TcpListener::bind, tls::lets_encrypt);
        tokio::join!(listen, self.publish_address(log));
    }

    /// Serves a stream that another host opens with [`Protocol::Web`] or [`Protocol::Tls`].
    pub async fn serve_host(&self, protocol: Protocol, stream: Stream) {
        let served = if protocol == Protocol::Tls {
            self.serve_tls(stream, None).await
        } else {
            connection::serve(stream, |request| self.answer_host(request)).await
        };
        if let Err(error) = served {
            tracing::debug!("the connection of another host ended: {error}");
        }
    }

    /// Returns the names whose certificates a public host needs: those of the public addresses, except
    /// for services that have their own.
    fn names(state: &State) -> BTreeSet<String> {
        let domains =
            state.declared.domains().filter(|(_, target)| !matches!(target, Target::Tls(_)));
        domains.map(|(name, _)| name.to_ascii_lowercase()).collect()
    }

    /// Publishes the addresses of this host as iroh determines them, while the configuration declares
    /// that it is public, or there is none. `locket deploy` makes the DNS records with them.
    async fn publish_address(&self, log: &impl Log) {
        let (mut state, mut reports) = (self.state.clone(), self.net.endpoint().net_report());
        let host = self.credential.name.to_string();
        let is_wanted = |state: &State| {
            state.number() == 0 || state.declared.public.contains(&self.credential.name)
        };
        loop {
            // A report without either address says that there is no connection at present.
            let address = reports.get().filter(NetReport::has_udp).map(|report| Address {
                ipv4: report.global_v4.map(|it| it.ip().to_string()),
                ipv6: report.global_v6.map(|it| it.ip().to_string()),
            });
            let wanted = is_wanted(&state.borrow());
            if let (Some(address), true) = (address, wanted) {
                publish(log, &host, [(host.clone(), address)].into()).await;
            }
            tokio::select! {
                _ = reports.updated() => {}
                _ = state.wait_for(|state| is_wanted(state) != wanted) => {}
            }
        }
    }
}
