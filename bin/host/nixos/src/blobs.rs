//! The blob role, on the builder's host and every object host: holding exactly the closures the
//! log references, and fetching the ones the host lacks from the other holders.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;

use anyhow::Result;
use identity::{EndpointId, Host, Id};
use iroh::Endpoint;
use log::{Log, Record};
use nix::System;
use object::Closure;
use object::server::Store;
use protocol::{Deploy, Status};
use tracing::warn;

/// Returns the closures the log references: the closure each host's newest `Deploy` names, and the
/// closure of the `Deploy` that matches each host's newest `Status`, the newest `Deploy` for that
/// host and system.
///
/// `deploys` and `statuses` hold each topic's records in the log's order.
pub(crate) fn keep(deploys: &[Record<Deploy>], statuses: &[Record<Status>]) -> BTreeSet<Closure> {
    let newest: BTreeMap<Id<Host>, Closure> = deploys
        .iter()
        .map(|record| (record.payload.host, record.payload.closure))
        .collect();
    let running: BTreeMap<EndpointId, &System> = statuses
        .iter()
        .map(|record| (record.author, &record.payload.system))
        .collect();
    let matching = running.into_iter().filter_map(|(host, system)| {
        deploys
            .iter()
            .rev()
            .find(|record| {
                EndpointId::from(record.payload.host) == host && &record.payload.system == system
            })
            .map(|record| record.payload.closure)
    });
    newest.into_values().chain(matching).collect()
}

/// Holds the closures the log references in `store`, refolding as the log moves: keeps exactly
/// them, and fetches each it lacks from `holders`, dialled with `endpoint`. A fetch that fails is
/// logged, and the next change to the log retries it.
///
/// # Errors
///
/// A fold that fails to open or ends, and the store failing to keep the closures.
pub(crate) async fn hold(
    store: Store,
    log: Log,
    endpoint: Endpoint,
    holders: BTreeSet<EndpointId>,
) -> Result<Infallible> {
    let mut deploys = log.fold::<Deploy, Vec<Record<Deploy>>>().await?;
    let mut statuses = log.fold::<Status, Vec<Record<Status>>>().await?;
    loop {
        let closures = keep(&deploys.borrow_and_update(), &statuses.borrow_and_update());
        store.keep(&closures).await?;
        for closure in closures {
            if let Err(error) = store
                .fetch(closure, &endpoint, holders.iter().copied())
                .await
            {
                warn!(%closure, error = &error as &dyn std::error::Error, "fetching a closure");
            }
        }
        tokio::select! {
            changed = deploys.changed() => changed?,
            changed = statuses.changed() => changed?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::Replay;

    // The recorded log's referenced closures are its decision: each host's newest deploy's, and
    // the deploy each host's newest status runs.
    #[test]
    fn keep_replays_to_the_known_answer() {
        let replay = Replay::read();
        assert_eq!(
            keep(&replay.deploys(), &replay.statuses()),
            replay.decisions.keep
        );
    }
}
