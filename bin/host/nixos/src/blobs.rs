//! The blob role, on the builder's host and every object host: holding exactly the closures the
//! log references, and fetching the ones the host lacks from the other holders.

use std::collections::BTreeSet;
use std::convert::Infallible;

use anyhow::Result;
use identity::EndpointId;
use iroh::Endpoint;
use lock::role::Topology;
use log::Log;
use object::Closure;
use object::server::Store;
use protocol::{Deploy, Status};
use tracing::warn;

use crate::fold::{Deploys, Statuses};

/// Returns the closures the log references for each host `topology` names: the closure of its
/// newest `Deploy`, and the closure of its newest `Deploy` of the system it runs, its newest
/// successful `Status`'s.
pub(crate) fn keep(
    deploys: &Deploys,
    statuses: &Statuses,
    topology: &Topology,
) -> BTreeSet<Closure> {
    topology
        .members
        .iter()
        .flat_map(|host| {
            let newest = deploys.system(*host);
            let running = statuses.system(EndpointId::from(*host));
            newest
                .into_iter()
                .chain(running)
                .filter_map(|system| deploys.closure(*host, system))
        })
        .collect()
}

/// Holds the closures the log references in `store`, refolding as the log moves: keeps exactly
/// them, and fetches each it lacks from the other holders `topology` names, dialled with
/// `endpoint`. A fetch that fails is logged, and the next change to the log retries it.
///
/// # Errors
///
/// A fold that fails to open or ends, and the store failing to keep the closures.
pub(crate) async fn hold(
    store: Store,
    log: Log,
    endpoint: Endpoint,
    topology: Topology,
) -> Result<Infallible> {
    let holders = holders(&topology, endpoint.id());
    let mut deploys = log.fold::<Deploy, Deploys>().await?;
    let mut statuses = log.fold::<Status, Statuses>().await?;
    loop {
        let closures = keep(
            &deploys.borrow_and_update(),
            &statuses.borrow_and_update(),
            &topology,
        );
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

/// Returns the other hosts that hold closures: the builder's and the object hosts, beside `own`.
fn holders(topology: &Topology, own: EndpointId) -> BTreeSet<EndpointId> {
    topology
        .builder
        .iter()
        .chain(&topology.object)
        .copied()
        .map(EndpointId::from)
        .filter(|holder| *holder != own)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::Replay;

    // The recorded log's referenced closures are its decision: for each host the topology names,
    // its newest deploy's, and the deploy of the system its newest successful status runs.
    #[test]
    fn keep_replays_to_the_known_answer() {
        let replay = Replay::read();
        assert_eq!(
            keep(&replay.deploys(), &replay.statuses(), &replay.topology),
            replay.decisions.keep
        );
    }
}
