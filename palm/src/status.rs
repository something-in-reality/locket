//! `palm status` — readiness: the latest converge outcome per host, folded
//! from the status topic over the mesh dial, reported against the committed
//! lock's host set.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use belmont_log::Fold;
use protocol::{Lock, Outcome, STATUS, Status};

use crate::dial;
use crate::seed::Seed;

/// The newest fact per host, by log order.
type Latest = BTreeMap<String, (u64, Status)>;

pub fn run(seed: &Seed, cluster: &Path) -> Result<()> {
    let lock_path = cluster.join("cluster.lock");
    let text = std::fs::read_to_string(&lock_path)
        .with_context(|| format!("reading {}", lock_path.display()))?;
    let lock = Lock::parse(&text).with_context(|| lock_path.display().to_string())?;

    let runtime = tokio::runtime::Runtime::new()?;
    let latest: Latest = runtime.block_on(async {
        let log = dial::log(seed, &lock).await?;
        Fold::new(Latest::new())
            .on::<Status>(STATUS, |latest: &mut Latest, fact| {
                let slot = latest.entry(fact.message.host.clone()).or_default();
                if fact.offset >= slot.0 {
                    *slot = (fact.offset, fact.message);
                }
            })
            .replay(&log)
            .await
    })?;

    for host in lock.hosts.keys() {
        match latest.get(host) {
            Some((_, s)) => {
                let verdict = match s.outcome() {
                    Outcome::Switched => "converged",
                    Outcome::Failed => "FAILED",
                    Outcome::Unspecified => "unknown — a future outcome this palm predates",
                };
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
