//! The `deploy` and `status` topics, folded: what the builder and the blob store decide from. A
//! payload stored twice folds to the same systems and closures.

use std::collections::BTreeMap;

use identity::{EndpointId, Host, Id};
use lock::ObjectId;
use log::{Offset, Record};
use nix::System;
use object::Closure;
use protocol::{Deploy, Status};

/// The `deploy` topic, folded: the system each host's newest `Deploy` names, the closure of each
/// host's newest `Deploy` of each system, and the newest record's offset and commit.
#[derive(Debug, Default)]
pub(crate) struct Deploys {
    systems: BTreeMap<Id<Host>, System>,
    closures: BTreeMap<Id<Host>, BTreeMap<System, Closure>>,
    newest: Option<(Offset, ObjectId)>,
}

impl Deploys {
    /// Returns the system `host`'s newest `Deploy` names.
    pub(crate) fn system(&self, host: Id<Host>) -> Option<&System> {
        self.systems.get(&host)
    }

    /// Returns the closure of `host`'s newest `Deploy` of `system`.
    pub(crate) fn closure(&self, host: Id<Host>, system: &System) -> Option<Closure> {
        self.closures.get(&host)?.get(system).copied()
    }

    /// Returns the offset of the newest `Deploy`.
    pub(crate) fn offset(&self) -> Option<Offset> {
        self.newest.map(|(offset, _)| offset)
    }

    /// Returns the commit the newest `Deploy` names.
    pub(crate) fn commit(&self) -> Option<ObjectId> {
        self.newest.map(|(_, commit)| commit)
    }
}

impl Extend<Record<Deploy>> for Deploys {
    fn extend<I: IntoIterator<Item = Record<Deploy>>>(&mut self, records: I) {
        for Record {
            offset, payload, ..
        } in records
        {
            let Deploy {
                host,
                commit,
                system,
                closure,
            } = payload;
            self.closures
                .entry(host)
                .or_default()
                .insert(system.clone(), closure);
            self.systems.insert(host, system);
            self.newest = Some((offset, commit));
        }
    }
}

/// The `status` topic, folded: the system each host runs, its newest successful `Status`'s, by the
/// host's endpoint.
#[derive(Debug, Default)]
pub(crate) struct Statuses(BTreeMap<EndpointId, System>);

impl Statuses {
    /// Returns the system the host at `endpoint` runs.
    pub(crate) fn system(&self, endpoint: EndpointId) -> Option<&System> {
        self.0.get(&endpoint)
    }
}

impl Extend<Record<Status>> for Statuses {
    fn extend<I: IntoIterator<Item = Record<Status>>>(&mut self, records: I) {
        self.0.extend(
            records
                .into_iter()
                .filter(|record| record.payload.result.is_ok())
                .map(|record| (record.author, record.payload.system)),
        );
    }
}
