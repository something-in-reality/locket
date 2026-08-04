//! The daemon's way to the log: [`LogDialer`] holds the at-home rule — the log
//! host speaks the broker's own loopback socket, every other host the same wire
//! over the mesh — dials the newest deploy fact's addresses ahead of the
//! closure's, and presents a credential derived from this host's root at each
//! dial. One bounded round per ask, so a log outage costs attempts and the
//! caller's backoff, never a hang.

use anyhow::{Context, Result, anyhow};
use belmont_log::{At, Log, ROOT_USER, credential};
use mesh::endpoint::EndpointAddr;
use mesh::{Endpoint, EndpointId};
use protocol::HostRoot;

/// One handle to everything a dial derives from. Cloning hands a task its
/// own copy; the root is reconstructed per clone so each carrier zeroizes
/// its own.
pub struct LogDialer {
    pub endpoint: Endpoint,
    /// Whether this host is the log's home — the closure's word, because
    /// the broker beside this daemon is the closure's doing.
    pub at_home: bool,
    /// The factless fallback: the closure's word where one was rendered,
    /// the credential's bootstrap values on the generic image.
    pub fallback: Vec<EndpointId>,
    /// The newest deploy fact's word on where the log is — written by the
    /// converge fold, empty until a fact names one.
    pub fact: tokio::sync::watch::Receiver<Vec<EndpointId>>,
    pub host: String,
    pub root: HostRoot,
}

impl Clone for LogDialer {
    fn clone(&self) -> Self {
        Self {
            endpoint: self.endpoint.clone(),
            at_home: self.at_home,
            fallback: self.fallback.clone(),
            fact: self.fact.clone(),
            host: self.host.clone(),
            root: HostRoot::new(*self.root.as_bytes()),
        }
    }
}

impl LogDialer {
    /// One bounded round: loopback at the log's home, and the mesh everywhere
    /// else — each named host tried once, the newest fact's list first and
    /// then whatever of the fallback it does not name. The fallback stays in
    /// the round because a log transition's fact names the new home before the
    /// new home answers, and the outgoing log keeps this host reachable until
    /// the incoming one is. Every leg is deadlined below this call, so the
    /// round costs attempts, never a hang.
    pub async fn dial(&self) -> Result<Log> {
        if self.at_home {
            return Log::open(
                At::Local(belmont_log::LOCAL.into()),
                ROOT_USER,
                &credential::root(&self.root),
            )
            .await
            .context("the broker beside this daemon");
        }
        let mut hosts = self.fact.borrow().clone();
        for id in &self.fallback {
            if !hosts.contains(id) {
                hosts.push(*id);
            }
        }
        let user = credential::user(&self.host);
        let secret = credential::host(&self.root);
        let mut outcome = Err(anyhow!(
            "no log host to dial: no deploy fact names one and the closure carries no fallback \
             — run palm release"
        ));
        for id in hosts {
            outcome = Log::open(
                At::Mesh(self.endpoint.clone(), EndpointAddr::new(id)),
                &user,
                &secret,
            )
            .await
            .with_context(|| format!("the log on {id}"));
            if outcome.is_ok() {
                break;
            }
        }
        outcome
    }
}
