//! The folds of the `deploy` and `status` topics, [`Deploys`] and [`Statuses`], and [`Folds`],
//! the view of them with the newest `Declaration` that the decisions read. Each fold's `insert` is
//! idempotent: a record delivered twice folds as once. Each decision is a method of [`Folds`],
//! reads the view and nothing else, and reads time only from records.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id};
use log::{Offset, Record};
use nix::System;
use semver::Version;

use crate::closure::Closure;
use crate::declaration::{Build, Declaration};
use crate::deploy::Deploy;
use crate::status::Status;
use crate::topology::Role;

/// The `deploy` topic folded per host: the `Deploy`s naming the newest declaration any `Deploy`
/// for the host names, the newest of each author. An author is kept as the log gives it, an
/// endpoint's id, and is read by the id of the builder a `Declaration` assigns.
///
/// A `Deploy` naming an older declaration than the one held for its host changes nothing, and
/// neither does one naming an offset at or after its own, which no `Declaration` it could have
/// been built from holds.
#[derive(Debug, Clone, Default)]
pub struct Deploys(BTreeMap<Id<Host>, HostDeploys>);

/// One host's `Deploy`s for one declaration, by author.
#[derive(Debug, Clone)]
struct HostDeploys {
    declaration: Offset,
    authors: BTreeMap<EndpointId, Record<Deploy>>,
}

impl Deploys {
    /// Folds `record` in, keyed by the host it reports on.
    pub fn insert(&mut self, record: Record<Deploy>) {
        let host = record.payload.host;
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
        let author = record.author;
        let held = deploys.authors.entry(author).or_insert(record.clone());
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
        let builder = declaration.payload.builder(host)?;
        let deploys = self.0.get(&host)?;
        (deploys.declaration == declaration.offset)
            .then(|| deploys.authors.get(&EndpointId::from(builder)))
            .flatten()
    }
}

/// The `status` topic folded per author: its newest `Status`, its newest successful one, and for
/// each system it failed to switch to, its newest failed `Status` naming it. An author is kept as
/// the log gives it, an endpoint's id, and is read by the id of the host whose endpoint it is.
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

    /// Returns the `Status`es whose author is `host`'s endpoint.
    fn of(&self, host: Id<Host>) -> Option<&HostStatuses> {
        self.0.get(&EndpointId::from(host))
    }

    /// Returns `host`'s newest `Status`.
    #[must_use]
    pub fn get(&self, host: Id<Host>) -> Option<&Record<Status>> {
        self.of(host).map(|statuses| &statuses.newest)
    }

    /// Returns whether each of `hosts` runs a belmont of at least `belmont`, as its newest
    /// `Status` reports. A host that has reported none counts as older: what it reads is
    /// unknown.
    #[must_use]
    pub fn run_at_least(
        &self,
        hosts: impl IntoIterator<Item = Id<Host>>,
        belmont: &Version,
    ) -> bool {
        hosts.into_iter().all(|host| {
            self.get(host)
                .is_some_and(|newest| newest.payload.belmont >= *belmont)
        })
    }

    /// Returns `host`'s newest successful `Status`: the system it runs.
    pub(crate) fn running(&self, host: Id<Host>) -> Option<&Record<Status>> {
        self.of(host)?.running.as_ref()
    }

    /// Returns `host`'s failed switch to `system`: its newest failed `Status` naming `system`,
    /// when that is newer than the record at `since`, the `Deploy` the switch was tried from.
    fn failure(&self, host: Id<Host>, system: &System, since: Offset) -> Option<&Record<Status>> {
        let failed = self.of(host)?.failed.get(system)?;
        (failed.offset > since).then_some(failed)
    }
}

/// The folds of the `deploy` and `status` topics with the newest `Declaration`: what every
/// decision over the log reads.
#[derive(Debug, Clone, Copy)]
pub struct Folds<'a> {
    pub(crate) declaration: &'a Record<Declaration>,
    pub(crate) deploys: &'a Deploys,
    pub(crate) statuses: &'a Statuses,
}

impl<'a> Folds<'a> {
    /// Returns the view of `deploys` and `statuses` with `declaration` as the newest
    /// `Declaration`.
    #[must_use]
    pub fn new(
        declaration: &'a Record<Declaration>,
        deploys: &'a Deploys,
        statuses: &'a Statuses,
    ) -> Self {
        Folds {
            declaration,
            deploys,
            statuses,
        }
    }

    /// Returns the newest `Declaration`.
    #[must_use]
    pub fn declaration(&self) -> &'a Record<Declaration> {
        self.declaration
    }

    /// Returns `host`'s `Deploy` for the newest `Declaration`: the newest one naming it from the
    /// builder the declaration assigns `host`.
    #[must_use]
    pub fn deploy(&self, host: Id<Host>) -> Option<&'a Record<Deploy>> {
        self.deploys.get(self.declaration, host)
    }

    /// Returns `host`'s newest successful `Status`: the system it runs.
    #[must_use]
    pub fn running(&self, host: Id<Host>) -> Option<&'a Record<Status>> {
        self.statuses.running(host)
    }

    /// Returns `host`'s failed switch to its target, the system the newest `Declaration` names
    /// for it: its newest failed `Status` naming the target, when that is newer than its `Deploy`
    /// ([`Folds::deploy`]). A host without that `Deploy` has no such failure.
    #[must_use]
    pub fn failure(&self, host: Id<Host>) -> Option<&'a Record<Status>> {
        let system = self.declaration.payload.build(host)?.system();
        let deploy = self.deploy(host)?;
        self.statuses.failure(host, &system, deploy.offset)
    }

    /// Returns the system `host` switches to from `committed`, the system it has committed, and
    /// its closure: the system the newest `Declaration` names for `host`, when that is another
    /// system, its `Deploy` ([`Folds::deploy`]) succeeded, and the switch to it has not failed
    /// since ([`Folds::failure`]). A newer `Deploy` therefore tries a failed system again, and a
    /// host that runs its target without having committed it, as one whose switch was cut short,
    /// switches to it again.
    #[must_use]
    pub fn target(&self, host: Id<Host>, committed: &System) -> Option<(System, Closure)> {
        let system = self.declaration.payload.build(host)?.system();
        let deploy = self.deploy(host)?;
        let closure = *deploy.payload.result.as_ref().ok()?;
        (system != *committed && self.failure(host).is_none()).then_some((system, closure))
    }

    /// Returns whether the log is missing `status` from `host`: for a successful switch, its
    /// newest successful `Status` names another system; for a failed one, the log holds no failed
    /// switch of `host` to that system newer than the record the switch was tried from, which is
    /// the host's `Deploy` ([`Folds::deploy`]) when the newest `Declaration` names the system for
    /// the host, and the log's first offset otherwise. A failure reported once therefore holds
    /// until the next `Deploy` of its system.
    #[must_use]
    pub fn missing(&self, host: Id<Host>, status: &Status) -> bool {
        match status.result {
            Ok(()) => self
                .running(host)
                .is_none_or(|held| held.payload.system != status.system),
            Err(_) => {
                let build = self.declaration.payload.build(host);
                let named = build.is_some_and(|build| build.system() == status.system);
                let deploy = self.deploy(host).filter(|_| named);
                let since = deploy.map_or_else(Offset::default, |deploy| deploy.offset);
                let failure = self.statuses.failure(host, &status.system, since);
                failure.is_none()
            }
        }
    }

    /// Returns what `builder` has yet to build: each host the newest `Declaration` assigns it
    /// that has no `Deploy` for that declaration, successful or failed, with the host's build, in
    /// the order of the hosts' ids.
    #[must_use]
    pub fn unbuilt(&self, builder: Id<Host>) -> Vec<(Id<Host>, &'a Build)> {
        let declaration = self.declaration;
        declaration
            .payload
            .assigned(builder)
            .filter(|(host, _)| self.deploy(*host).is_none())
            .collect()
    }

    /// Returns the closures `host` tags in its blob store.
    ///
    /// An object host tags the closure of every build of the newest `Declaration`, and for each
    /// host the closure of its successful `Deploy` ([`Folds::deploy`]). A builder tags the
    /// closure of each build assigned to it, and the closure of each such `Deploy` it authored.
    /// Any other host tags nothing.
    #[must_use]
    pub fn tags(&self, host: Id<Host>) -> BTreeSet<Closure> {
        let declaration = &self.declaration.payload;
        let object = declaration.topology().holds(host, Role::Object);
        let builds = declaration.builds().iter();
        let kept = builds.filter(|(_, build)| object || build.builder == Some(host));
        let closures = kept.flat_map(|(deployed, build)| {
            let deploy = self.deploy(*deployed);
            let system = deploy.and_then(|deploy| deploy.payload.result.as_ref().ok().copied());
            [Some(build.closure), system]
        });
        closures.flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use identity::SecretKey;
    use nix::StorePath;

    use super::*;

    fn host(seed: u8) -> Id<Host> {
        let key = SecretKey::from_bytes(&[seed; 32]).public();
        key.to_string().parse().expect("an id")
    }

    fn status(offset: u64, host: Id<Host>, belmont: Version) -> Record<Status> {
        let path = format!("/nix/store/{}-nixos-system", "a".repeat(32));
        Record {
            offset: Offset::from(offset),
            time: "2026-11-18T09:00:00Z".parse().expect("a time"),
            author: host.into(),
            payload: Status {
                system: nix::test_utils::system(path.parse::<StorePath>().expect("a store path")),
                result: Ok(()),
                belmont,
            },
        }
    }

    // Every host runs at least a belmont once the newest `Status` of each reports it or a newer
    // one; a host that reports an older one, or none, holds the cluster at the version before.
    #[test]
    fn hosts_run_at_least_the_belmont_their_newest_status_reports() {
        let (older, newer) = (Version::new(0, 51, 0), Version::new(0, 52, 0));
        let (a, b) = (host(1), host(2));
        let mut statuses = Statuses::default();
        assert!(!statuses.run_at_least([a], &older), "no status");
        statuses.insert(status(1, a, older.clone()));
        statuses.insert(status(2, b, newer.clone()));
        assert!(statuses.run_at_least([a, b], &older));
        assert!(
            !statuses.run_at_least([a, b], &newer),
            "a reports the older"
        );
        assert!(statuses.run_at_least([b], &newer));
        statuses.insert(status(3, a, newer.clone()));
        assert!(statuses.run_at_least([a, b], &newer));
        assert!(statuses.run_at_least([], &newer));
    }
}
