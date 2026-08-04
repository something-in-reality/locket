//! Palm's one entry into the network: the log, over the mesh. An ephemeral
//! endpoint is minted from the cluster seed per invocation and dropped — palm
//! is not a host; it has no closure and publishes no facts about itself. The
//! dial target is derived live from the seed, never recorded.

use anyhow::{Context, Result};
use belmont_log::{At, Log};
use identity::{Cluster, Seed};
use protocol::Lock;

/// Open the cluster's log across the mesh. Nothing is presented: the
/// connection proves possession of the cluster's own endpoint key, and the
/// log host's front logs the carried stream in.
pub async fn log(cluster: &Seed<Cluster>, lock: &Lock) -> Result<Log> {
    let log_host = lock.log_hosts().first().context(
        "the lock declares no log host and palm dials only the log — declare one in \
         cluster.toml, then run palm apply",
    )?;
    let target = cluster.child(&log_host.parse()?).endpoint_id();
    let endpoint = mesh::endpoint::bind(cluster.endpoint_key(), 0)
        .await
        .context("binding the operator's ephemeral endpoint")?;
    Log::open(At::Mesh(endpoint, target.into()))
        .await
        .with_context(|| format!("reaching the log on `{log_host}` over the mesh"))
}
