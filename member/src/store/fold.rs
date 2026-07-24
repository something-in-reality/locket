//! The fold: closure facts → the in-memory index. Recovery is replay — the
//! consumer starts at offset zero and never commits.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use event_log::{Cursor, Log};
use futures_util::{StreamExt, pin_mut};
use palm::converge::protocol::{self, PathInfo};
use tracing::warn;

/// The index: store hash → the path's fact, shared with the face.
pub type Index = Arc<RwLock<HashMap<String, PathInfo>>>;

/// Fold one fact in: an idempotent insert keyed by store hash. The store
/// hash determines the path's content, so re-delivery and any arrival order
/// converge to the same map.
pub fn apply(index: &mut HashMap<String, PathInfo>, fact: PathInfo) {
    index.insert(fact.store_hash.clone(), fact);
}

/// Consume the closure topic from offset zero into `index`, forever. No
/// committed position exists: boot replays the whole topic, then tails it.
pub async fn run(log: Log, index: Index) -> Result<()> {
    let stream = log.consume("store", protocol::CLOSURE, Cursor::Beginning)?;
    pin_mut!(stream);
    while let Some(event) = stream.next().await {
        let event = event.context("reading the closure topic")?;
        if event.is::<PathInfo>() {
            match event.decode::<PathInfo>() {
                Ok(fact) => apply(&mut index.write().expect("index lock"), fact),
                Err(e) => warn!(
                    error = format!("{e:#}"),
                    offset = event.offset,
                    "skipping undecodable closure fact"
                ),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(n: u8) -> PathInfo {
        PathInfo {
            store_path: format!("/nix/store/{}-pkg-{n}", "h".repeat(31)),
            store_hash: format!("{}{n:x}", "h".repeat(31)),
            nar_hash: format!("sha256-{n}"),
            nar_size: u64::from(n) * 100,
            references: vec![format!("{}0-dep", "h".repeat(30))],
            signatures: vec![format!("cluster:{n}")],
            ca: None,
            blob_hash: format!("{n:064x}"),
            blob_size: u64::from(n) * 100,
        }
    }

    #[test]
    fn shuffled_replay_with_redelivery_folds_to_the_same_index() {
        let facts: Vec<PathInfo> = (0..8).map(fact).collect();
        let mut ordered = HashMap::new();
        for f in &facts {
            apply(&mut ordered, f.clone());
        }

        // Reversed, rotated, and every fact delivered twice: the map must
        // not notice.
        let mut disordered: Vec<PathInfo> = facts.iter().rev().cloned().collect();
        disordered.rotate_left(3);
        disordered.extend(facts.iter().cloned());
        let mut shuffled = HashMap::new();
        for f in disordered {
            apply(&mut shuffled, f);
        }

        assert_eq!(ordered, shuffled);
    }
}
