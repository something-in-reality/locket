//! [`Operator`]: the cluster as `belmont` reaches it: its locked declaration, and this process's
//! endpoint, bound under a fresh key that the cluster's key signs, which each host admits.

use std::fmt::Display;
use std::future::Future;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use identity::{EndpointId, Name, Root, Seed};
use iroh::Endpoint;
use iroh::endpoint::presets;
use iroh_mdns_address_lookup::MdnsAddressLookup;
use log::Log;
use protocol::admission::Client;

use crate::settings::Settings;

/// How long a host has to answer before `belmont` gives up on it.
pub(crate) const ANSWER: Duration = Duration::from_secs(15);

/// The cluster as `belmont` reaches it: its locked declaration, and this process's admission
/// client, which holds its endpoint.
#[derive(Debug)]
pub(crate) struct Operator {
    pub(crate) declaration: lock::Declaration,
    client: Client,
}

impl Operator {
    /// Opens the declaration `settings` names and reads the root seed, then binds as
    /// [`Operator::new`] binds.
    pub(crate) async fn open(settings: &Settings) -> Result<Operator> {
        let (_, dir) = settings.cluster()?;
        let declaration = lock::Declaration::open(&dir).with_context(|| {
            format!(
                "reading the declaration at {}; run `belmont lock` first",
                dir.display()
            )
        })?;
        Operator::new(declaration, &settings.root()?).await
    }

    /// Binds an endpoint under a fresh key, with n0's relays and discovery and mDNS, which
    /// presents the signature of the cluster's key `root` derives to each host before connecting
    /// to it, and admits the hosts the declaration names.
    pub(crate) async fn new(declaration: lock::Declaration, root: &Seed<Root>) -> Result<Operator> {
        let cluster = root.child(declaration.name());
        let hosts = declaration.topology().hosts().values().copied();
        let builder = Endpoint::builder(presets::N0).address_lookup(MdnsAddressLookup::builder());
        let client = Client::bind(builder, &cluster, hosts.map(EndpointId::from))
            .await
            .context("binding this process's endpoint")?;
        Ok(Operator {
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

/// Awaits `future` for [`ANSWER`], and refuses with `host` named when it takes longer.
pub(crate) async fn answer<T>(host: impl Display, future: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(ANSWER, future)
        .await
        .map_err(|_| anyhow!("{host} did not answer within {} s", ANSWER.as_secs()))
}
