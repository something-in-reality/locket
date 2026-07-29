//! Palm's one entry into the network: the log, over the mesh. An ephemeral
//! endpoint is derived from the seed per invocation and dropped — palm is
//! not a member; it has no closure and publishes no facts about itself. The
//! dial target is derived live from the seed, never recorded.

use anyhow::{Context, Result};
use belmont_log::{At, Log, ROOT_USER};
use protocol::Lock;

use crate::seed::{Seed, host_root, log_token, operator_endpoint_key};

/// Open the cluster's log: dial the log host's derived endpoint id and
/// authenticate with the seed-derived broker credential.
pub async fn log(seed: &Seed, lock: &Lock) -> Result<Log> {
    let log_host = lock
        .log_hosts()
        .first()
        .context("the cluster names no log host — nothing to dial")?;
    let target = mesh::identity::endpoint_id(&host_root(seed, &lock.cluster, log_host));
    let endpoint = mesh::endpoint::bind(operator_endpoint_key(seed, &lock.cluster), 0)
        .await
        .context("binding the operator's ephemeral endpoint")?;
    let token = log_token(seed, &lock.cluster);
    Log::open_as(At::Mesh(endpoint, target.into()), ROOT_USER, token.trim())
        .await
        .with_context(|| format!("reaching the log on `{log_host}` over the mesh"))
}
