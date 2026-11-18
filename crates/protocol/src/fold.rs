//! The folds of the `deploy` and `status` topics, [`Deploys`] and [`Statuses`], and the decisions
//! that read them. Each fold's `insert` is idempotent: a record delivered twice folds as once.
//! Each decision is a method of a fold, reads the folds it is given and nothing else, and reads
//! time only from records.

use std::collections::BTreeMap;

use identity::{EndpointId, Host, Id};
use log::{Offset, Record};
use nix::System;
use object::Closure;

use crate::record::{Build, Declaration, Deploy, Status};

/// The `deploy` topic folded per host: the host's newest `Deploy`, its newest successful one, and
/// for each system a successful one named, the offset and closure of the newest that did.
///
/// A host's `Deploy`s order by their declaration's offset, then by their own: one naming an older
/// declaration than the one held for its host changes nothing.
#[derive(Debug, Clone, Default)]
pub struct Deploys(BTreeMap<EndpointId, HostDeploys>);

/// One host's `Deploy`s, folded.
#[derive(Debug, Clone)]
struct HostDeploys {
    newest: Record<Deploy>,
    succeeded: Option<Record<Deploy>>,
    systems: BTreeMap<System, (Offset, Closure)>,
}

/// Returns the order of a host's `Deploy`s: by declaration, then by offset.
fn order(record: &Record<Deploy>) -> (Offset, Offset) {
    (record.payload.declaration, record.offset)
}

impl Deploys {
    /// Folds `record` in, keyed by the host it deploys.
    pub fn insert(&mut self, record: Record<Deploy>) {
        let host = EndpointId::from(record.payload.host);
        let deploys = match self.0.get_mut(&host) {
            Some(deploys) if order(&deploys.newest) > order(&record) => return,
            Some(deploys) => deploys,
            None => self.0.entry(host).or_insert_with(|| HostDeploys {
                newest: record.clone(),
                succeeded: None,
                systems: BTreeMap::new(),
            }),
        };
        if let Ok((system, closure)) = &record.payload.result {
            deploys
                .systems
                .insert(system.clone(), (record.offset, *closure));
            deploys.succeeded = Some(record.clone());
        }
        deploys.newest = record;
    }

    /// Returns `host`'s newest `Deploy`: of its newest declaration, the newest record.
    #[must_use]
    pub fn get(&self, host: Id<Host>) -> Option<&Record<Deploy>> {
        self.0
            .get(&EndpointId::from(host))
            .map(|deploys| &deploys.newest)
    }

    /// Returns the system `host` switches to from `running`, and its closure: the system of its
    /// newest successful `Deploy`, when that is another system and `statuses` holds no failed
    /// switch of `host` to it ([`Statuses::failure`]). A `Deploy` of the system appended after a
    /// failed switch resets the failure.
    #[must_use]
    pub fn switch(
        &self,
        statuses: &Statuses,
        host: Id<Host>,
        running: &System,
    ) -> Option<&(System, Closure)> {
        let target = self.succeeded(host)?.payload.result.as_ref().ok()?;
        let (system, _) = target;
        (system != running && statuses.failure(self, host, system).is_none()).then_some(target)
    }

    /// Returns what `builder` has yet to build of `declaration`, the newest `Declaration`: each
    /// host the declaration assigns it that has no `Deploy` for that declaration, successful or
    /// failed, with the host's build, in the order of the hosts' names.
    #[must_use]
    pub fn unbuilt<'a>(
        &self,
        declaration: &'a Record<Declaration>,
        builder: Id<Host>,
    ) -> Vec<(Id<Host>, &'a Build)> {
        let deployed = |host: Id<Host>| {
            self.get(host)
                .is_some_and(|deploy| deploy.payload.declaration >= declaration.offset)
        };
        declaration
            .payload
            .assigned(builder)
            .filter(|(host, _)| !deployed(*host))
            .collect()
    }

    /// Returns `host`'s newest successful `Deploy`.
    pub(crate) fn succeeded(&self, host: Id<Host>) -> Option<&Record<Deploy>> {
        self.0.get(&EndpointId::from(host))?.succeeded.as_ref()
    }

    /// Returns the offset and closure of `host`'s newest successful `Deploy` naming `system`.
    pub(crate) fn deployed(&self, host: Id<Host>, system: &System) -> Option<(Offset, Closure)> {
        self.0
            .get(&EndpointId::from(host))?
            .systems
            .get(system)
            .copied()
    }
}

/// The `status` topic folded per host, by its author: the host's newest `Status`, its newest
/// successful one, and for each system it failed to switch to, its newest failed `Status` naming
/// it.
#[derive(Debug, Clone, Default)]
pub struct Statuses(BTreeMap<EndpointId, HostStatuses>);

/// One host's `Status`es, folded.
#[derive(Debug, Clone)]
struct HostStatuses {
    newest: Record<Status>,
    running: Option<Record<Status>>,
    failed: BTreeMap<System, Record<Status>>,
}

impl Statuses {
    /// Folds `record` in, keyed by its author.
    pub fn insert(&mut self, record: Record<Status>) {
        let statuses = self.0.entry(record.author).or_insert_with(|| HostStatuses {
            newest: record.clone(),
            running: None,
            failed: BTreeMap::new(),
        });
        let held = match &record.payload.result {
            Ok(()) => statuses.running.get_or_insert_with(|| record.clone()),
            Err(_) => statuses
                .failed
                .entry(record.payload.system.clone())
                .or_insert_with(|| record.clone()),
        };
        if held.offset <= record.offset {
            *held = record.clone();
        }
        if statuses.newest.offset <= record.offset {
            statuses.newest = record;
        }
    }

    /// Returns `host`'s newest `Status`.
    #[must_use]
    pub fn get(&self, host: Id<Host>) -> Option<&Record<Status>> {
        self.0
            .get(&EndpointId::from(host))
            .map(|statuses| &statuses.newest)
    }

    /// Returns `host`'s newest successful `Status`: the system it runs.
    #[must_use]
    pub fn running(&self, host: Id<Host>) -> Option<&Record<Status>> {
        self.0.get(&EndpointId::from(host))?.running.as_ref()
    }

    /// Returns `host`'s failed switch to `system`: its newest failed `Status` naming `system`,
    /// when it is newer than `host`'s newest successful `Deploy` naming `system` in `deploys`.
    /// Converge switches to `system` again only after a newer `Deploy` of it.
    #[must_use]
    pub fn failure(
        &self,
        deploys: &Deploys,
        host: Id<Host>,
        system: &System,
    ) -> Option<&Record<Status>> {
        let failed = self.0.get(&EndpointId::from(host))?.failed.get(system)?;
        deploys
            .deployed(host, system)
            .is_none_or(|(deployed, _)| deployed < failed.offset)
            .then_some(failed)
    }

    /// Returns whether the log is missing `status` from `host`: for a successful switch, its
    /// newest successful `Status` names another system; for a failed one, the log holds no failed
    /// switch of `host` to that system ([`Statuses::failure`]).
    #[must_use]
    pub fn missing(&self, deploys: &Deploys, host: Id<Host>, status: &Status) -> bool {
        match status.result {
            Ok(()) => self
                .running(host)
                .is_none_or(|held| held.payload.system != status.system),
            Err(_) => self.failure(deploys, host, &status.system).is_none(),
        }
    }
}
