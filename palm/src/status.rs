//! `palm status` — readiness: the latest converge outcome per host, folded
//! from the status topic over the mesh dial, reported against the committed
//! lock's host set.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use belmont_log::Fold;
use identity::{Root, Seed};
use protocol::{Lock, Outcome, STATUS, Status};

use crate::dial;

/// The newest fact per host, by log order.
type Latest = BTreeMap<String, (u64, Status)>;

/// How much of a store path's hash a status line carries: enough to tell two
/// closures apart at a glance.
const SHORT: usize = 12;

/// A closure path as the report names it — its store name, cut to [`SHORT`]
/// characters. The string arrives off the wire, so the cut lands on a
/// character boundary whatever a peer published.
fn short(closure: &str) -> &str {
    let name = closure.rsplit('/').next().unwrap_or(closure);
    match name.char_indices().nth(SHORT) {
        Some((end, _)) => &name[..end],
        None => name,
    }
}

/// How much of a detail one status line carries.
const DETAIL: usize = 120;

/// A detail as the one-line report carries it: the first line, cut to
/// [`DETAIL`] characters — a Failed's detail is a unit result and a journal
/// tail, and the journal belongs to the journal.
fn brief(detail: &str) -> String {
    let line = detail.lines().next().unwrap_or_default();
    let cut = match line.char_indices().nth(DETAIL) {
        Some((end, _)) => &line[..end],
        None => line,
    };
    if cut.len() < detail.len() {
        format!("{cut}…")
    } else {
        cut.to_string()
    }
}

pub fn run(seed: &Seed<Root>, cluster: &Path) -> Result<()> {
    let lock_path = cluster.join("cluster.lock");
    let text = std::fs::read_to_string(&lock_path)
        .with_context(|| format!("reading {}", lock_path.display()))?;
    let lock = Lock::parse(&text).with_context(|| lock_path.display().to_string())?;

    // The cluster the seed mints from here down; nothing below sees the root.
    let cluster = seed.child(&lock.cluster.parse()?);
    let runtime = tokio::runtime::Runtime::new()?;
    let latest: Latest = runtime.block_on(async {
        let log = dial::log(&cluster, &lock).await?;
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
                let outcome = match s.outcome() {
                    Outcome::Switched => "converged",
                    Outcome::Failed => "FAILED",
                    Outcome::Unspecified => "unknown — a future outcome this palm predates",
                };
                let closure = short(&s.closure);
                match s.detail.is_empty() {
                    true => println!("{host}: {outcome} → {closure}"),
                    false => println!("{host}: {outcome} → {closure} ({})", brief(&s.detail)),
                }
            }
            None => println!("{host}: no status — never converged through the log"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closure_reads_as_the_head_of_its_store_name() {
        assert_eq!(
            short("/nix/store/pp8rjcdv7d9mm9nwlnyxayi8r250i5iy-palm-0.1.0"),
            "pp8rjcdv7d9m"
        );
        assert_eq!(short("short"), "short");
    }

    /// The closure comes off the wire, so any bytes a peer published have to
    /// report rather than panic.
    #[test]
    fn a_closure_no_peer_should_have_sent_still_reports() {
        assert_eq!(short("ααααααααααααα"), "αααααααααααα");
        assert_eq!(short(""), "");
    }

    /// A Failed detail carries a journal tail; the report keeps one line of
    /// it and says there is more.
    #[test]
    fn a_detail_reports_as_one_bounded_line() {
        assert_eq!(brief("switched"), "switched");
        assert_eq!(brief("result=exit-code\njournal line"), "result=exit-code…");
        let long = "α".repeat(DETAIL + 5);
        let cut = brief(&long);
        assert!(cut.ends_with('…'));
        assert_eq!(cut.chars().count(), DETAIL + 1);
        assert_eq!(brief(""), "");
    }
}
