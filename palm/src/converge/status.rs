//! `palm status <cluster-dir>`: the plane's answer to "what did the builder
//! do with my rev?" — the latest [`Status`](protocol::Status) per host,
//! folded from the status topic. Reads the committed lock for the host set and
//! authenticates as the operator reader derived from the seed.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::Seed;
use crate::converge::protocol::Status;
use crate::lock::Lock;
use crate::seed::identity;

pub fn run(seed: &Seed, cluster: &Path) -> Result<()> {
    let lock_path = cluster.join("cluster.lock");
    let text = std::fs::read_to_string(&lock_path)
        .with_context(|| format!("reading {}", lock_path.display()))?;
    let lock: Lock =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", lock_path.display()))?;

    // The operator reader row the last ceremony provisioned: the username is a
    // lock fact, its credential re-derived from the seed here. A wrong seed
    // simply fails auth at the broker.
    let user = lock
        .operator_log
        .as_deref()
        .unwrap_or(identity::OPERATOR_LOG_USER);
    let token = identity::operator_log_token(seed, &lock.cluster)?;

    let latest = tokio::runtime::Runtime::new()?.block_on(async {
        let log = event_log::Log::open_as(event_log::LOCAL, user, token.trim()).await?;
        let mut latest: BTreeMap<String, Status> = BTreeMap::new();
        for e in log.replay(crate::converge::protocol::STATUS).await? {
            if let Ok(s) = e.decode::<Status>() {
                latest.insert(s.host.clone(), s);
            }
        }
        Ok::<_, anyhow::Error>(latest)
    })?;

    for host in lock.hosts.keys() {
        match latest.get(host.as_str()) {
            Some(s) => {
                let verdict = if s.ok { "converged" } else { "FAILED" };
                let closure = s.closure.rsplit('/').next().unwrap_or(&s.closure);
                let closure = &closure[..closure.len().min(12)];
                match s.detail.is_empty() {
                    true => println!("{host}: {verdict} → {closure}"),
                    false => println!("{host}: {verdict} → {closure} ({})", s.detail),
                }
            }
            None => println!("{host}: no status — never converged through the log"),
        }
    }
    Ok(())
}
