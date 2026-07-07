//! `palm status <cluster-dir>`: the plane's answer to "what did the builder
//! do with my rev?" — the latest [`Status`](protocol::Status) per host,
//! folded from the status topic. Seedless: reads the committed lock for the
//! host set and the log through the local carry.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::converge::protocol::Status;
use crate::lock::Lock;

pub fn run(cluster: &Path) -> Result<()> {
    let lock_path = cluster.join("cluster.lock");
    let text = std::fs::read_to_string(&lock_path)
        .with_context(|| format!("reading {}", lock_path.display()))?;
    let lock: Lock =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", lock_path.display()))?;

    let latest = tokio::runtime::Runtime::new()?.block_on(async {
        let log = event_log::Log::open(event_log::LOCAL).await?;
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
