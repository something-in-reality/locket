//! The folds of the `deploy` and `status` topics, [`Deploys`] and [`Statuses`], and the decisions
//! that read them. Each fold's `insert` is idempotent: a record delivered twice folds as once.
//! Each decision is a method of a fold, reads the folds and the newest `Declaration` it is given
//! and nothing else, and reads time only from records.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id};
use log::{Offset, Record};
use nix::System;
use object::Closure;

use crate::record::{Build, Declaration, Deploy, Status};
use crate::topology::Role;

/// The `deploy` topic folded per host: the `Deploy`s naming the newest declaration any `Deploy`
/// for the host names, the newest of each author.
///
/// A `Deploy` naming an older declaration than the one held for its host changes nothing, and
/// neither does one naming an offset at or after its own, which no `Declaration` it could have
/// been built from holds.
#[derive(Debug, Clone, Default)]
pub struct Deploys(BTreeMap<EndpointId, HostDeploys>);

/// One host's `Deploy`s for one declaration, by author.
#[derive(Debug, Clone)]
struct HostDeploys {
    declaration: Offset,
    authors: BTreeMap<EndpointId, Record<Deploy>>,
}

impl Deploys {
    /// Folds `record` in, keyed by the host it reports on.
    pub fn insert(&mut self, record: Record<Deploy>) {
        let host = EndpointId::from(record.payload.host);
        let declaration = record.payload.declaration;
        if declaration >= record.offset {
            return;
        }
        let deploys = self.0.entry(host).or_insert_with(|| HostDeploys {
            declaration,
            authors: BTreeMap::new(),
        });
        if declaration < deploys.declaration {
            return;
        }
        if declaration > deploys.declaration {
            deploys.declaration = declaration;
            deploys.authors.clear();
        }
        let held = deploys
            .authors
            .entry(record.author)
            .or_insert(record.clone());
        if held.offset < record.offset {
            *held = record;
        }
    }

    /// Returns `host`'s `Deploy` for `declaration`: the newest one naming it from the builder it
    /// assigns `host`.
    #[must_use]
    pub fn get(
        &self,
        declaration: &Record<Declaration>,
        host: Id<Host>,
    ) -> Option<&Record<Deploy>> {
        let (_, builder) = declaration.payload.build(host)?;
        let deploys = self.0.get(&EndpointId::from(host))?;
        (deploys.declaration == declaration.offset)
            .then(|| deploys.authors.get(&EndpointId::from(builder?)))
            .flatten()
    }

    /// Returns the system `host` switches to from `running`, and its closure: the system
    /// `declaration`, the newest `Declaration`, names for `host`, when that is another system,
    /// its `Deploy` for `declaration` ([`Deploys::get`]) succeeded, and `statuses` holds no failed
    /// switch of `host` to it newer than that `Deploy`. A newer `Deploy` therefore tries a failed
    /// system again.
    #[must_use]
    pub fn switch(
        &self,
        declaration: &Record<Declaration>,
        statuses: &Statuses,
        host: Id<Host>,
        running: &System,
    ) -> Option<(System, Closure)> {
        let (build, _) = declaration.payload.build(host)?;
        let system = build.system();
        let deploy = self.get(declaration, host)?;
        let closure = *deploy.payload.result.as_ref().ok()?;
        let failed = statuses.failure(host, &system, deploy.offset).is_some();
        (system != *running && !failed).then_some((system, closure))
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
        declaration
            .payload
            .assigned(builder)
            .filter(|(host, _)| self.get(declaration, *host).is_none())
            .collect()
    }

    /// Returns the closures `host` tags in its blob store, `declaration` being the newest
    /// `Declaration`.
    ///
    /// An object host tags the closure of every build, and for each host the closure of its
    /// successful `Deploy` for this declaration ([`Deploys::get`]). A builder tags the closure of
    /// each build assigned to it, and the closure of each such `Deploy` it authored. Any other
    /// host tags nothing.
    #[must_use]
    pub fn tags(&self, declaration: &Record<Declaration>, host: Id<Host>) -> BTreeSet<Closure> {
        let topology = &declaration.payload.topology;
        let holds = |role| {
            topology
                .name(&host.into())
                .is_some_and(|name| topology.holds(role, name))
        };
        let (object, builder) = (holds(Role::Object), holds(Role::Builder));
        let builds = &declaration.payload.builds;
        let derivations: Vec<Closure> = if object {
            builds.values().map(|build| build.closure).collect()
        } else {
            let assigned = declaration.payload.assigned(host);
            assigned.map(|(_, build)| build.closure).collect()
        };
        let systems = topology
            .hosts()
            .values()
            .filter_map(|deployed| self.get(declaration, *deployed))
            .filter(|deploy| object || (builder && deploy.author == EndpointId::from(host)))
            .filter_map(|deploy| deploy.payload.result.as_ref().ok().copied());
        derivations.into_iter().chain(systems).collect()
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
    /// when that is newer than the record at `since`, the `Deploy` the switch was tried from.
    #[must_use]
    pub fn failure(
        &self,
        host: Id<Host>,
        system: &System,
        since: Offset,
    ) -> Option<&Record<Status>> {
        let failed = self.0.get(&EndpointId::from(host))?.failed.get(system)?;
        (failed.offset > since).then_some(failed)
    }

    /// Returns whether the log is missing `status` from `host`: for a successful switch, its
    /// newest successful `Status` names another system; for a failed one, the log holds no failed
    /// switch of `host` to that system newer than the record at `since` ([`Statuses::failure`]).
    #[must_use]
    pub fn missing(&self, host: Id<Host>, status: &Status, since: Offset) -> bool {
        match status.result {
            Ok(()) => self
                .running(host)
                .is_none_or(|held| held.payload.system != status.system),
            Err(_) => self.failure(host, &status.system, since).is_none(),
        }
    }
}
