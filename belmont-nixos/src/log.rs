//! The daemon's way to the log. [`LogDialer`] holds the local-broker rule: a
//! log host uses the broker's own loopback socket under the account its units
//! share, and every other host takes the same wire over the mesh. It dials the
//! newest Deploy's addresses ahead of the closure's. Across the mesh
//! nothing is presented: the connection is the credential, and the log host's
//! front logs the carried stream in. One bounded round per request, so a log
//! outage costs attempts and the caller's backoff, never a hang.

use anyhow::{Context, Result, anyhow};
use belmont_log::{Account, At, Log};
use futures_util::future::BoxFuture;
use identity::EndpointId;
use iroh::{Endpoint, EndpointAddr};
use protocol::Topology;

/// One handle to everything a dial needs. Cloning gives a task its own copy.
#[derive(Clone, Debug)]
pub(crate) struct LogDialer {
    /// This host's mesh endpoint, which every mesh dial goes out from.
    pub endpoint: Endpoint,
    /// The broker beside this daemon, present exactly on a log host.
    ///
    /// It comes from the config the closure carries, because that broker is the
    /// closure's doing.
    pub local: Option<Account>,
    /// The fallback used before the first Deploy.
    ///
    /// The config the closure carries where one was rendered, the credential's
    /// bootstrap values on the generic image.
    pub fallback: Vec<EndpointId>,
    /// The cluster's newest topology, written by the converge fold; `None`
    /// until a Deploy names one.
    pub topology: tokio::sync::watch::Receiver<Option<Topology>>,
}

/// One bounded round per ask, so a log outage costs attempts and the caller's
/// backoff, never a hang.
impl belmont_log::Dial for LogDialer {
    fn dial(
        &self,
    ) -> BoxFuture<'_, std::result::Result<Log, Box<dyn std::error::Error + Send + Sync>>> {
        Box::pin(async move { Ok(LogDialer::dial(self).await?) })
    }
}

impl LogDialer {
    /// Dials the log in one bounded round: loopback on a log host, and the mesh
    /// everywhere else.
    ///
    /// Each named host is tried once, the newest Deploy's list first and then
    /// whatever of the fallback it does not name.
    ///
    /// The fallback stays in the round because a log transition's Deploy names
    /// the new log host before that host answers, and the outgoing log keeps
    /// this host reachable until the incoming one is. Every leg is deadlined
    /// below this call, so the round costs attempts, never a hang.
    pub(crate) async fn dial(&self) -> Result<Log> {
        if let Some(account) = &self.local {
            return Log::open(At::Local(belmont_log::LOCAL.into(), account.clone()))
                .await
                .context("the broker beside this daemon");
        }
        let mut hosts = self
            .topology
            .borrow()
            .as_ref()
            .map(|topology| topology.log.clone())
            .unwrap_or_default();
        for id in &self.fallback {
            if !hosts.contains(id) {
                hosts.push(*id);
            }
        }
        let mut outcome = Err(anyhow!(
            "no log host to dial: no Deploy names one and the closure carries no fallback; \
             publish a build to the cluster's log"
        ));
        for id in hosts {
            outcome = Log::open(At::Mesh(self.endpoint.clone(), EndpointAddr::new(id)))
                .await
                .with_context(|| format!("the log on {id}"));
            if outcome.is_ok() {
                break;
            }
        }
        outcome
    }
}
