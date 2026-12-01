//! The folds of the `deploy` and `status` topics, [`Deploys`] and [`Statuses`], and [`Folds`],
//! the view of them with the newest `Declaration` that the decisions read. Each fold's `insert` is
//! idempotent: a record delivered twice folds as once. Each decision is a method of [`Folds`],
//! reads the view and nothing else, and reads time only from records.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id};
use log::{Offset, Record};
use nix::System;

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

    /// Returns the offset of the record `host`'s switch to its target is tried from: its `Deploy`
    /// ([`Folds::deploy`]) when the newest `Declaration` assigns its build a builder, and the
    /// newest `Declaration` when the host builds its own system.
    fn tried(&self, host: Id<Host>) -> Option<Offset> {
        match self.declaration.payload.build(host)?.builder {
            Some(_) => self.deploy(host).map(|deploy| deploy.offset),
            None => Some(self.declaration.offset),
        }
    }

    /// Returns `host`'s failed switch to its target, the system the newest `Declaration` names
    /// for it: its newest failed `Status` naming the target, when that is newer than the record
    /// the switch is tried from, which is its `Deploy` ([`Folds::deploy`]), or the newest
    /// `Declaration` for a host that builds its own system. A host without that record has no
    /// such failure.
    #[must_use]
    pub fn failure(&self, host: Id<Host>) -> Option<&'a Record<Status>> {
        let system = self.declaration.payload.build(host)?.system();
        self.statuses.failure(host, &system, self.tried(host)?)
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

    /// Returns the build `host` builds and switches to itself from `running`, the system it runs:
    /// the build the newest `Declaration` names for `host`, when it assigns the build no builder,
    /// its system is another than `running`, and the switch to it has not failed since that
    /// declaration ([`Folds::failure`]). A newer `Declaration` therefore tries a failed system
    /// again.
    #[must_use]
    pub fn build(&self, host: Id<Host>, running: &System) -> Option<&'a Build> {
        let build = self.declaration.payload.build(host)?;
        let due = build.builder.is_none() && build.system() != *running;
        (due && self.failure(host).is_none()).then_some(build)
    }

    /// Returns whether the log is missing `status` from `host`: for a successful switch, its
    /// newest successful `Status` names another system; for a failed one, the log holds no failed
    /// switch of `host` to that system newer than the record the switch was tried from, which is
    /// the host's `Deploy` ([`Folds::deploy`]), or the newest `Declaration` for a host that
    /// builds its own system, when the newest `Declaration` names the system for the host, and
    /// the log's first offset otherwise. A failure reported once therefore holds until the next
    /// `Deploy` of its system, or the next `Declaration`.
    #[must_use]
    pub fn missing(&self, host: Id<Host>, status: &Status) -> bool {
        match status.result {
            Ok(()) => self
                .running(host)
                .is_none_or(|held| held.payload.system != status.system),
            Err(_) => {
                let build = self.declaration.payload.build(host);
                let named = build.is_some_and(|build| build.system() == status.system);
                let since = self.tried(host).filter(|_| named).unwrap_or_default();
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
    use std::collections::BTreeMap;

    use identity::SecretKey;
    use nix::test_utils::{derivation, system};

    use super::*;
    use crate::progress::{Failure, Progress};
    use crate::topology::{Roles, Topology};

    /// The id of the host whose endpoint key is 32 bytes of `seed`.
    fn host(seed: u8) -> Id<Host> {
        let endpoint = SecretKey::from_bytes(&[seed; 32]).public();
        endpoint.to_string().parse().expect("an id")
    }

    /// The darwin host, which builds its own system.
    fn laptop() -> Id<Host> {
        host(2)
    }

    /// The toplevel of the darwin system of generation `generation`.
    fn toplevel(generation: u8) -> System {
        let digest = format!("{generation:0>32}");
        let path = format!("/nix/store/{digest}-darwin-system-26.11");
        system(path.parse().expect("a store path"))
    }

    /// The declaration at `offset` of `server`, which holds every role, and the laptop, whose
    /// build of generation `generation` no builder is assigned.
    fn declaration(offset: u64, generation: u8) -> Record<Declaration> {
        let name = |text: &str| text.parse().expect("a name");
        let roles = Roles::new(name("server"), vec![name("server")], vec![name("server")]);
        let hosts = BTreeMap::from([(name("server"), host(1)), (name("laptop"), laptop())]);
        let topology = Topology::new(hosts, roles.expect("the roles"), BTreeMap::new());
        let out_path = toplevel(generation).store_path().clone();
        let drv_path = format!("{out_path}.drv").parse().expect("a store path");
        let build = Build {
            derivation: derivation(drv_path, out_path),
            closure: [generation; 32].into(),
            builder: None,
        };
        let builds = BTreeMap::from([(laptop(), build)]);
        let topology = topology.expect("a topology");
        Record {
            offset: Offset::from(offset),
            time: "2026-12-01T09:00:00Z".parse().expect("a time"),
            author: SecretKey::from_bytes(&[9; 32]).public(),
            payload: Declaration::new(topology, builds).expect("a declaration"),
        }
    }

    /// The laptop's `Status` at `offset`: of generation `generation`, failed with `error` or
    /// successful.
    fn status(offset: u64, generation: u8, error: Option<&str>) -> Record<Status> {
        let result = error.map(str::to_owned).map_or(Ok(()), Err);
        Record {
            offset: Offset::from(offset),
            time: "2026-12-01T09:00:00Z".parse().expect("a time"),
            author: EndpointId::from(laptop()),
            payload: Status::new(toplevel(generation), result),
        }
    }

    // A host whose build no builder is assigned builds and switches to its target itself, from the
    // declaration alone, and is pending until its `Status` names the target.
    #[test]
    fn host_without_a_builder_builds_its_target_from_the_declaration() {
        let declaration = declaration(4, 2);
        let (deploys, mut statuses) = (Deploys::default(), Statuses::default());
        statuses.insert(status(1, 1, None));
        let folds = Folds::new(&declaration, &deploys, &statuses);
        let build = folds.build(laptop(), &toplevel(1)).expect("a build");
        assert_eq!(build.system(), toplevel(2));
        assert_eq!(folds.build(laptop(), &toplevel(2)), None);
        assert_eq!(folds.target(laptop(), &toplevel(1)), None);
        assert_eq!(folds.progress(laptop()), Some(Progress::Pending));
        assert_eq!(folds.build(host(1), &toplevel(1)), None);

        statuses.insert(status(5, 2, None));
        let folds = Folds::new(&declaration, &deploys, &statuses);
        assert_eq!(folds.progress(laptop()), Some(Progress::Running));
    }

    // A switch that failed after the declaration holds until the next declaration, which tries
    // the system again; the failure is missing once per declaration.
    #[test]
    fn failed_switch_of_a_host_without_a_builder_holds_until_the_next_declaration() {
        let first = declaration(4, 2);
        let (deploys, mut statuses) = (Deploys::default(), Statuses::default());
        statuses.insert(status(1, 1, None));
        let failed = Status::new(toplevel(2), Err("failed to activate".to_owned()));
        assert!(Folds::new(&first, &deploys, &statuses).missing(laptop(), &failed));

        statuses.insert(status(5, 2, Some("failed to activate")));
        let folds = Folds::new(&first, &deploys, &statuses);
        assert_eq!(folds.build(laptop(), &toplevel(1)), None);
        assert!(!folds.missing(laptop(), &failed));
        let failure = Failure::Switch("failed to activate".to_owned());
        assert_eq!(folds.progress(laptop()), Some(Progress::Failed(failure)));

        let second = declaration(6, 2);
        let folds = Folds::new(&second, &deploys, &statuses);
        assert!(folds.build(laptop(), &toplevel(1)).is_some());
        assert!(folds.missing(laptop(), &failed));
        assert_eq!(folds.progress(laptop()), Some(Progress::Pending));
    }
}
