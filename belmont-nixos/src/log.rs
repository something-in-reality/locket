//! The daemon's way to the log — [`Reach`], shared by every duty: the
//! at-home rule in one place (the log host speaks the broker's own loopback
//! socket, every other member the same wire over the mesh), the address
//! taken from the newest deploy fact's word with the closure's word as the
//! factless fallback, and one bounded round per ask. Nothing here waits a
//! log out: a round that finds no broker is an error the asking duty paces
//! with its own backoff, so a log outage degrades convergence only.
//!
//! What this host presents is derived from its credential at each dial. At
//! home that is the broker's root, whose credential is a leaf of this very
//! host's root and nobody else's; away it is this member's own account,
//! which the seed-holder provisioned under the same family.

use anyhow::{Context, Result, anyhow};
use belmont_log::{At, Log, ROOT_USER, credential};
use mesh::endpoint::EndpointAddr;
use mesh::{Endpoint, EndpointId};
use protocol::HostRoot;

/// One handle to everything a dial derives from. Cloning hands a duty its
/// own copy; the root is reconstructed per clone so each carrier zeroizes
/// its own.
pub struct Reach {
    pub endpoint: Endpoint,
    /// Whether this host is the log's home — the closure's word, because
    /// the broker beside this daemon is the closure's doing.
    pub at_home: bool,
    /// The factless fallback: the closure's word where one was rendered,
    /// the credential's birth values on the generic image.
    pub fallback: Vec<EndpointId>,
    /// The newest deploy fact's word on where the log is — written by the
    /// converge fold, empty until a fact names one.
    pub fact: tokio::sync::watch::Receiver<Vec<EndpointId>>,
    pub host: String,
    pub root: HostRoot,
}

impl Clone for Reach {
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

impl Reach {
    /// One bounded round: loopback at the log's home, and the mesh
    /// everywhere else — each named host tried once, in order: the newest
    /// fact's list first, then whatever of the fallback it does not name.
    /// The fallback stays in the round because a log transition's fact
    /// names the new home before the new home answers — the outgoing log
    /// keeps this member reachable until the incoming one is. Every leg is
    /// deadlined below this call (the loopback connect in the client, the
    /// dial and every exchange in the mesh transport), so the round costs
    /// attempts, never a hang.
    ///
    /// A genesis log host reaches here with its broker already beside it:
    /// the machine boots into the pool's closure and `crate::genesis` has
    /// settled ownership before anything asks for the log.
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
        let secret = credential::member(&self.root);
        let mut outcome = Err(anyhow!("no log host to dial"));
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
