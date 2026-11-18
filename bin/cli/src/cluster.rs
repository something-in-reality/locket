//! [`Cluster`]: the cluster as `belmont` reaches it: its declaration, and this process's endpoint,
//! bound under a fresh key that the cluster's key signs, which each host admits.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::future::Future;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use identity::{EndpointId, Name, Root, Seed};
use iroh::Endpoint;
use log::Log;
use protocol::Relay;
use protocol::admission::Client;

use crate::settings::Settings;

/// How long a host has to answer before `belmont` gives up on it.
pub(crate) const ANSWER: Duration = Duration::from_secs(15);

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

    /// Binds an endpoint under a fresh key, on the relay the declaration states or n0's, which
    /// presents the signature of the cluster's key `root` derives to each host before connecting
    /// to it, and admits the hosts the declaration names.
    pub(crate) async fn new(declaration: lock::Declaration, root: &Seed<Root>) -> Result<Cluster> {
        let cluster = root.child(declaration.name());
        let hosts = declaration.topology().hosts().values().copied();
        let builder = Endpoint::builder(Relay::from(declaration.relay().cloned()));
        let client = Client::bind(builder, &cluster, hosts.map(EndpointId::from))
            .await
            .context("binding this process's endpoint")?;
        Ok(Cluster {
            declaration,
            client,
        })
    }

    /// Awaits `verb`, then closes this process's endpoint whatever `verb` returned, so each host
    /// sees its connections close as the process ends. A host holds a connection its peer left
    /// open until it times out, and takes it for a failed one.
    pub(crate) async fn close_after<T>(&self, verb: impl Future<Output = T>) -> T {
        let output = verb.await;
        self.endpoint().close().await;
        output
    }

    /// Returns this process's endpoint.
    pub(crate) fn endpoint(&self) -> &Endpoint {
        self.client.endpoint()
    }

    /// Returns the cluster's log, and the name of the host that holds it.
    pub(crate) fn log(&self) -> (Log<identity::Cluster>, Name) {
        let topology = self.declaration.topology();
        let name = topology.roles().log().clone();
        let id = topology.hosts()[&name];
        (Log::new(self.endpoint().clone(), id), name)
    }
}

/// Awaits `future` for [`ANSWER`], and refuses with `host` named when it takes longer.
pub(crate) async fn answer<T>(host: impl Display, future: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(ANSWER, future)
        .await
        .map_err(|_| anyhow!("{host} did not answer within {} s", ANSWER.as_secs()))
}
