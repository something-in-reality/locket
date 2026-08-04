//! Palm's one entry into the network: the log, over the mesh. An ephemeral
//! endpoint is derived from the seed per invocation and dropped — palm is
//! not a host; it has no closure and publishes no facts about itself. The
//! dial target is derived live from the seed, never recorded.

use anyhow::{Context, Result};
use belmont_log::{At, Log, ROOT_USER, credential};
use protocol::Lock;

use crate::seed::{Seed, host_root, operator_endpoint_key};

/// Open the cluster's log as the broker's root. The credential is a leaf of
/// the *log host's* root — which the seed reaches and the log host derives
/// for itself — so the operator and the broker agree without either holding
/// a copy of the other's.
pub async fn log(seed: &Seed, lock: &Lock) -> Result<Log> {
    let log_host = lock.log_hosts().first().context(
        "the lock declares no log host and palm dials only the log — declare one in \
             cluster.toml, then run palm apply",
    )?;
    let root = host_root(seed, &lock.cluster, log_host);
    let target = mesh::identity::endpoint_id(&root);
    let endpoint = mesh::endpoint::bind(operator_endpoint_key(seed, &lock.cluster), 0)
        .await
        .context("binding the operator's ephemeral endpoint")?;
    Log::open(
        At::Mesh(endpoint, target.into()),
        ROOT_USER,
        &credential::root(&root),
    )
    .await
    .with_context(|| format!("reaching the log on `{log_host}` over the mesh"))
}

/// Give every host the lock names an account on the broker, under a
/// credential derived from its own root. The broker and a host share no root,
/// so nothing on the cluster can derive what a host presents — the
/// seed-holder, who derives both sides, is what makes them agree. Idempotent:
/// an existing account is brought to the current derivation in place, so a
/// host added to the declaration joins the log at the next release.
pub async fn provision(seed: &Seed, lock: &Lock, log: &Log) -> Result<()> {
    for host in lock.hosts.keys() {
        let root = host_root(seed, &lock.cluster, host);
        log.ensure_host(
            &credential::user(host),
            &credential::host(&root),
            &publishes(lock, host),
        )
        .await
        .with_context(|| format!("provisioning `{host}` on the log"))?;
    }
    Ok(())
}

/// The topics this host appends to, derived from where the lock places the
/// services. Every host publishes the outcome of acting on its instruction; a
/// builder host additionally publishes the closure facts and the deploys that
/// root them. BUILD is the seed-holder's alone — `palm release` writes it as
/// the broker's root, so no host's grant names it.
fn publishes(lock: &Lock, host: &str) -> Vec<&'static str> {
    let mut topics = vec![protocol::STATUS];
    if lock.builder_hosts().iter().any(|builder| builder == host) {
        topics.extend([protocol::CLOSURE, protocol::DEPLOY]);
    }
    topics
}
