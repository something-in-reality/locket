//! [`Cluster`]: the cluster as `belmont` reaches it: its declaration, and this process's endpoint,
//! bound under a fresh key that the cluster's key signs, which each host admits.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::future::Future;

use anyhow::{Context as _, Result, anyhow};
use identity::{EndpointId, Name, Root, Seed};
use iroh::Endpoint;
use iroh::endpoint::presets;
use log::{ANSWER, Log};
use protocol::admission::Client;

use crate::settings::Settings;

/// The cluster as `belmont` reaches it: its declaration, and this process's admission client,
/// which holds its endpoint.
#[derive(Debug)]
pub(crate) struct Cluster {
    pub(crate) declaration: lock::Declaration,
    client: Client,
}

impl Cluster {
    /// Reads the root seed and opens the declaration `settings` names, resolving what
    /// `cluster.lock` lacks, then binds as [`Cluster::new`] binds.
    pub(crate) async fn open(settings: &Settings) -> Result<Cluster> {
        let root = settings.root()?;
        let declaration = settings.declaration(&root, &BTreeSet::new()).await?;
        Cluster::new(declaration, &root).await
    }

    /// Binds an endpoint under a fresh key, with n0's relays and lookup, which
    /// presents the signature of the cluster's key `root` derives to each host before connecting
    /// to it, and admits the hosts the declaration names.
    pub(crate) async fn new(declaration: lock::Declaration, root: &Seed<Root>) -> Result<Cluster> {
        let cluster = root.child(declaration.name());
        let hosts = declaration.topology().hosts().values().copied();
        let builder = Endpoint::builder(presets::N0);
        let client = Client::bind(builder, &cluster, hosts.map(EndpointId::from))
            .await
            .context("binding this process's endpoint")?;
        Ok(Cluster {
            declaration,
            client,
        })
    }

    /// Returns this process's endpoint.
    pub(crate) fn endpoint(&self) -> &Endpoint {
        self.client.endpoint()
    }

    /// Returns the cluster's log, and the name of the host that holds it.
    pub(crate) fn log(&self) -> (Log, Name) {
        let topology = self.declaration.topology();
        let name = topology.roles().log.clone();
        let id = topology.hosts()[&name];
        (Log::new(self.endpoint().clone(), id.into()), name)
    }
}

/// Awaits `future` for the log's bound, [`ANSWER`], which is `belmont`'s for every host, and
/// refuses with `host` named when it takes longer.
pub(crate) async fn answer<T>(host: impl Display, future: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(ANSWER, future)
        .await
        .map_err(|_| anyhow!("{host} did not answer within {} s", ANSWER.as_secs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // `belmont` waits for a host as long as the log's client waits for the log, and no longer.
    #[tokio::test(start_paused = true)]
    async fn answer_waits_the_logs_bound() {
        let started = tokio::time::Instant::now();
        let refused = answer("the log's host `a`", std::future::pending::<()>()).await;
        assert_eq!(started.elapsed(), ANSWER);
        let refused = refused
            .expect_err("a host that does not answer")
            .to_string();
        assert_eq!(refused, "the log's host `a` did not answer within 30 s");
    }
}
