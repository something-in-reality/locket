//! [`Folds`] of the `declaration`, `deploy` and `status` topics, and [`Ref`], whose methods are
//! the decisions; [`Progresses`], the `progress` topic folded, which decides nothing.
//!
//! Each fold's `insert` is idempotent: a record delivered twice folds as once. Each decision reads
//! the folds alone, and time only from records.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id};
use log::{Log, Offset, Record};
use nix::System;
use tokio::sync::watch;

use crate::closure::Closure;
use crate::declaration::{Build, Declaration, Declarations};
use crate::deploy::Deploy;
use crate::error::{Error, Result};
use crate::progress::{Progress, Stage};
use crate::status::Status;
use crate::topology::{Role, Topology};

/// The `deploy` topic folded per host: for the newest declaration any of the host's `Deploy`s
/// names, the newest `Deploy` of each author, by endpoint id.
///
/// A `Deploy` naming an older declaration than the one held, or an offset at or after its own,
/// which it cannot have been built from, changes nothing.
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
        match deploys.authors.entry(record.author) {
            Entry::Vacant(vacant) => {
                vacant.insert(record);
            }
            Entry::Occupied(mut held) if held.get().offset < record.offset => {
                held.insert(record);
            }
            Entry::Occupied(_) => {}
        }
    }

    /// Returns `host`'s newest `Deploy` for `declaration` from the builder it assigns `host`.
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

/// The `status` topic folded per author, by endpoint id: its newest `Status`, its newest
/// successful one, and its newest failed one for each system.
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

    /// Returns `host`'s newest failed `Status` naming `system`, if it is newer than `since`.
    fn failure(&self, host: Id<Host>, system: &System, since: Offset) -> Option<&Record<Status>> {
        let failed = self.of(host)?.failed.get(system)?;
        (failed.offset > since).then_some(failed)
    }
}

/// The `progress` topic folded per host: for the newest declaration any of the host's `Progress`
/// names, the furthest `Progress` of each author, by endpoint id: the one at the latest stage, and
/// of those the newest.
///
/// A `Progress` naming an older declaration than the one held, or an offset at or after its own,
/// changes nothing. An author's furthest stands while a record of an earlier stage arrives after
/// it, as one appended late or a stage tried again. It is not one of the [`Folds`]: a reader
/// folds it alone and reads it through [`Ref::progress`].
#[derive(Debug, Clone, Default)]
pub struct Progresses(BTreeMap<Id<Host>, HostProgress>);

/// One host's `Progress` for one declaration, by author.
#[derive(Debug, Clone)]
struct HostProgress {
    declaration: Offset,
    authors: BTreeMap<EndpointId, Record<Progress>>,
}

impl Progresses {
    /// Folds `record` in, keyed by the host it reports on.
    pub fn insert(&mut self, record: Record<Progress>) {
        let declaration = record.payload.declaration;
        if declaration >= record.offset {
            return;
        }
        let progress = self
            .0
            .entry(record.payload.host)
            .or_insert_with(|| HostProgress {
                declaration,
                authors: BTreeMap::new(),
            });
        if declaration < progress.declaration {
            return;
        }
        if declaration > progress.declaration {
            progress.declaration = declaration;
            progress.authors.clear();
        }
        match progress.authors.entry(record.author) {
            Entry::Vacant(vacant) => {
                vacant.insert(record);
            }
            Entry::Occupied(mut held) if furthest(held.get()) < furthest(&record) => {
                held.insert(record);
            }
            Entry::Occupied(_) => {}
        }
    }

    /// Returns `host`'s furthest `Progress` for `declaration` from the host or the builder it
    /// assigns `host`.
    #[must_use]
    pub fn get(
        &self,
        declaration: &Record<Declaration>,
        host: Id<Host>,
    ) -> Option<&Record<Progress>> {
        let build = declaration.payload.build(host)?;
        let progress = self.0.get(&host)?;
        if progress.declaration != declaration.offset {
            return None;
        }
        let authors = std::iter::once(host).chain(build.builder);
        let held = authors.filter_map(|author| progress.authors.get(&EndpointId::from(author)));
        held.max_by_key(|record| furthest(record))
    }
}

/// Returns the order of `record` among one host's `Progress`: by stage, then by offset.
fn furthest(record: &Record<Progress>) -> (Stage, Offset) {
    (record.payload.stage, record.offset)
}

/// Where the system a host moves to comes from ([`Ref::next`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The system's closure, which the host's builder built and its `Deploy` names.
    Closure(Closure),
    /// The build the newest `Declaration` assigns no builder, which the host builds itself.
    Build(Build),
}

/// The folds of the `declaration`, `deploy` and `status` topics, kept current by the log's
/// client.
///
/// Every decision reads them through [`Folds::borrow`]. Clones share the folds.
///
/// # Examples
///
/// ```no_run
/// use identity::{Host, Id};
/// use log::Log;
/// use protocol::Folds;
///
/// # async fn read(log: Log, host: Id<Host>) -> log::Result<()> {
/// let mut folds = Folds::fold(&log).await?;
/// folds.wait_for(|folds| folds.running(host).is_some()).await.ok();
/// let phase = folds.borrow().phase(host);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Folds {
    declarations: Declarations,
    deploys: watch::Receiver<Deploys>,
    statuses: watch::Receiver<Statuses>,
}

impl Folds {
    /// Returns the folds `declarations`, `deploys` and `statuses`, each from [`Log::fold`].
    #[must_use]
    pub fn new(
        declarations: Declarations,
        deploys: watch::Receiver<Deploys>,
        statuses: watch::Receiver<Statuses>,
    ) -> Self {
        Folds {
            declarations,
            deploys,
            statuses,
        }
    }

    /// Returns folds that hold `declaration`, `deploys` and `statuses` and never change: a wait on
    /// them ends at once.
    #[cfg(any(test, feature = "test-utils"))]
    #[must_use]
    pub fn of(
        declaration: Option<Record<Declaration>>,
        deploys: Deploys,
        statuses: Statuses,
    ) -> Self {
        Folds::new(
            watch::channel(declaration).1,
            watch::channel(deploys).1,
            watch::channel(statuses).1,
        )
    }

    /// Folds the `declaration`, `deploy` and `status` topics of `log` ([`Log::fold`]).
    ///
    /// # Errors
    ///
    /// The errors of [`Log::fold`].
    pub async fn fold(log: &Log) -> log::Result<Self> {
        let (declarations, deploys, statuses) = tokio::try_join!(
            log.fold(Declaration::newest),
            log.fold(Deploys::insert),
            log.fold(Statuses::insert),
        )?;
        Ok(Folds::new(declarations, deploys, statuses))
    }

    /// Returns the folds as they stand, as [`watch::Receiver::borrow`] does.
    ///
    /// Each fold stays locked while the value lives, so drop it before any wait.
    #[must_use]
    pub fn borrow(&self) -> Ref<'_> {
        Ref {
            declaration: self.declarations.borrow(),
            deploys: self.deploys.borrow(),
            statuses: self.statuses.borrow(),
        }
    }

    /// Returns once a fold has changed since this value last returned.
    ///
    /// # Errors
    ///
    /// [`RecvError`](watch::error::RecvError) if a fold ends.
    pub async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        tokio::select! {
            changed = self.declarations.changed() => changed,
            changed = self.deploys.changed() => changed,
            changed = self.statuses.changed() => changed,
        }
    }

    /// Returns once `f` of the folds holds, as [`watch::Receiver::wait_for`] does.
    ///
    /// # Errors
    ///
    /// [`RecvError`](watch::error::RecvError) if a fold ends before `f` holds.
    pub async fn wait_for(
        &mut self,
        mut f: impl FnMut(&Ref<'_>) -> bool,
    ) -> Result<(), watch::error::RecvError> {
        loop {
            if f(&self.borrow()) {
                return Ok(());
            }
            self.changed().await?;
        }
    }

    /// Returns once the newest `Declaration` names `system` for no host
    /// ([`Declaration::names`]), or the declaration fold ends.
    pub async fn undeclared(&self, system: &System) {
        let mut newest = self.declarations.clone();
        let undeclared = newest.wait_for(|newest| {
            let named = newest.as_ref().map(|newest| newest.payload.names(system));
            named != Some(true)
        });
        let _ = undeclared.await;
    }
}

/// The [`Folds`] borrowed, whose methods are the decisions over the log.
///
/// Without a `Declaration`, every decision answers that nothing is due.
#[derive(Debug)]
pub struct Ref<'a> {
    declaration: watch::Ref<'a, Option<Record<Declaration>>>,
    deploys: watch::Ref<'a, Deploys>,
    statuses: watch::Ref<'a, Statuses>,
}

impl Ref<'_> {
    /// Returns the newest `Declaration`.
    #[must_use]
    pub fn declaration(&self) -> Option<&Record<Declaration>> {
        self.declaration.as_ref()
    }

    /// Returns the `deploy` topic's fold.
    #[must_use]
    pub fn deploys(&self) -> &Deploys {
        &self.deploys
    }

    /// Returns the `status` topic's fold.
    #[must_use]
    pub fn statuses(&self) -> &Statuses {
        &self.statuses
    }

    /// Refuses `declared`, the topology a new `Declaration` gives the hosts, when it names another
    /// host for the log than the newest `Declaration` and either host has no `Status`: a host that
    /// has reported runs a process, which follows the log before it leads it and keeps it until
    /// it is handed over. Without a `Declaration`, nothing is refused.
    ///
    /// # Errors
    ///
    /// [`Error::Unreported`] naming the first host without a `Status`.
    pub fn kept(&self, declared: &Topology) -> Result<()> {
        let Some(newest) = self.declaration() else {
            return Ok(());
        };
        let holding = newest.payload.topology();
        let (held, named) = (holding.roles().log(), declared.roles().log());
        if held == named {
            return Ok(());
        }
        let hosts = [
            (held, holding.hosts().get(held)),
            (named, declared.hosts().get(named)),
        ];
        for (host, id) in hosts {
            if id.and_then(|id| self.statuses().get(*id)).is_none() {
                return Err(Error::Unreported {
                    host: host.clone(),
                    held: held.clone(),
                    named: named.clone(),
                });
            }
        }
        Ok(())
    }

    /// Returns `host`'s newest `Deploy` for the newest `Declaration`, from its assigned builder.
    #[must_use]
    pub fn deploy(&self, host: Id<Host>) -> Option<&Record<Deploy>> {
        self.deploys.get(self.declaration()?, host)
    }

    /// Returns how far `host`'s way to the system the newest `Declaration` names for it has come:
    /// the furthest `Progress` of `progresses` toward that declaration from the host or its
    /// builder ([`Progresses::get`]), until the host's newest successful `Status` names the
    /// system.
    ///
    /// A `Progress` toward an older declaration is ignored. A failed build or switch leaves the
    /// `Progress` of the stage it stopped at.
    #[must_use]
    pub fn progress<'p>(
        &self,
        progresses: &'p Progresses,
        host: Id<Host>,
    ) -> Option<&'p Record<Progress>> {
        let declaration = self.declaration()?;
        let system = declaration.payload.build(host)?.system();
        let runs = self.running(host);
        if runs.is_some_and(|status| status.payload.system == system) {
            return None;
        }
        progresses.get(declaration, host)
    }

    /// Returns `host`'s newest successful `Status`: the system it runs.
    #[must_use]
    pub fn running(&self, host: Id<Host>) -> Option<&Record<Status>> {
        self.statuses.running(host)
    }

    /// Returns the offset of the record `host`'s switch to its target is tried from: its
    /// `Deploy` if a builder builds it, else the newest `Declaration`.
    fn tried(&self, host: Id<Host>) -> Option<Offset> {
        let declaration = self.declaration()?;
        match declaration.payload.build(host)?.builder {
            Some(_) => self.deploy(host).map(|deploy| deploy.offset),
            None => Some(declaration.offset),
        }
    }

    /// Returns `host`'s failed switch to its target, the system the newest `Declaration` names
    /// for it.
    ///
    /// A failure is the newest failed `Status` naming the target that is newer than the record the
    /// switch is tried from: the host's `Deploy` ([`Ref::deploy`]), or the newest `Declaration`
    /// for a host that builds its own system. Without that record there is no failure.
    #[must_use]
    pub fn failure(&self, host: Id<Host>) -> Option<&Record<Status>> {
        let system = self.declaration()?.payload.build(host)?.system();
        self.statuses.failure(host, &system, self.tried(host)?)
    }

    /// Returns the host the newest `Declaration` names for the log.
    #[must_use]
    pub fn log(&self) -> Option<Id<Host>> {
        let topology = self.declaration()?.payload.topology();
        topology.hosts().get(topology.roles().log()).copied()
    }

    /// Returns the host `holder`, which leads the log, hands it over to.
    ///
    /// That is the host the newest `Declaration` names for the log, if it is another host whose
    /// newest successful `Status` names its declared system. That host folds its own copy of the
    /// log, so the `Status` shows the copy holds the `Declaration`.
    #[must_use]
    pub fn successor(&self, holder: Id<Host>) -> Option<Id<Host>> {
        let named = self.log().filter(|named| *named != holder)?;
        let system = self.declaration()?.payload.build(named)?.system();
        let running = self.running(named)?;
        (running.payload.system == system).then_some(named)
    }

    /// Returns the system `host` moves to from its committed system `from`, and its source.
    ///
    /// The target is the system the newest `Declaration` names for `host`, if it differs from
    /// `from` and its switch has not failed ([`Ref::failure`]). A build with a builder comes as
    /// the closure of its successful `Deploy` ([`Ref::deploy`]) and is not due before it; a build
    /// without one, as a Mac's, the host builds itself.
    ///
    /// A host that `leads` the log moves nowhere while the newest `Declaration` names another
    /// host for the log: the new system lacks the log's seed, so the host keeps its own until it
    /// has handed the log over.
    ///
    /// A newer `Deploy`, or for a host that builds its own system a newer `Declaration`, retries a
    /// failed system; a host running its target uncommitted, as after an interrupted switch,
    /// switches again.
    #[must_use]
    pub fn next(&self, host: Id<Host>, from: &System, leads: bool) -> Option<(System, Source)> {
        if leads && self.log() != Some(host) {
            return None;
        }
        let build = self.declaration()?.payload.build(host)?;
        let system = build.system();
        if system == *from || self.failure(host).is_some() {
            return None;
        }
        let source = match build.builder {
            Some(_) => Source::Closure(*self.deploy(host)?.payload.result.as_ref().ok()?),
            None => Source::Build(build.clone()),
        };
        Some((system, source))
    }

    /// Returns whether the log lacks `status` from `host`.
    ///
    /// A successful status is missing unless the host's newest successful `Status` names its
    /// system. A failed one is missing unless the log holds a failed switch to its system: newer
    /// than the record the switch is tried from (see [`Ref::failure`]) if the newest `Declaration`
    /// names that system for the host, and any otherwise. A failure reported once therefore holds
    /// until the next `Deploy` of its system or the next `Declaration`.
    #[must_use]
    pub fn missing(&self, host: Id<Host>, status: &Status) -> bool {
        match status.result {
            Ok(()) => self
                .running(host)
                .is_none_or(|held| held.payload.system != status.system),
            Err(_) => {
                let build = self
                    .declaration()
                    .and_then(|newest| newest.payload.build(host));
                let named = build.is_some_and(|build| build.system() == status.system);
                let since = self.tried(host).filter(|_| named).unwrap_or_default();
                let failure = self.statuses.failure(host, &status.system, since);
                failure.is_none()
            }
        }
    }

    /// Returns what `builder` has yet to build: each host the newest `Declaration` assigns it
    /// without a `Deploy` for that declaration, with its build, by host id.
    #[must_use]
    pub fn unbuilt(&self, builder: Id<Host>) -> Vec<(Id<Host>, &Build)> {
        let Some(declaration) = self.declaration() else {
            return Vec::new();
        };
        declaration
            .payload
            .assigned(builder)
            .filter(|(host, _)| self.deploy(*host).is_none())
            .collect()
    }

    /// Returns the closures `host` tags in its blob store.
    ///
    /// An object host tags the closure of every build of the newest `Declaration`, and for each
    /// host the closure of its successful `Deploy` ([`Ref::deploy`]). A builder tags the
    /// closure of each build assigned to it, and the closure of each such `Deploy` it authored.
    /// Any other host tags nothing.
    #[must_use]
    pub fn tags(&self, host: Id<Host>) -> BTreeSet<Closure> {
        let Some(declaration) = self.declaration() else {
            return BTreeSet::new();
        };
        let declaration = &declaration.payload;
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
    use crate::plan::{Failure, Phase};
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
        let roles = Roles::new(vec![name("server")], vec![name("server")]);
        let hosts = BTreeMap::from([(name("server"), host(1)), (name("laptop"), laptop())]);
        let topology = Topology::new(hosts, roles.expect("the roles"));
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

    /// Returns the folds holding `declaration`, `deploys` and `statuses`.
    fn folds(declaration: &Record<Declaration>, deploys: &Deploys, statuses: &Statuses) -> Folds {
        Folds::of(Some(declaration.clone()), deploys.clone(), statuses.clone())
    }

    // A declaration that moves the log is refused while either host has no `Status`; the same
    // log host, a log without a declaration, and a move between hosts that both reported refuse
    // nothing.
    #[test]
    fn a_move_of_the_log_takes_both_hosts_reporting() {
        let newest = declaration(4, 2);
        let name = |text: &str| text.parse().expect("a name");
        let roles = Roles::new(vec![name("laptop"), name("server")], vec![name("server")]);
        let hosts = newest.payload.topology().hosts().clone();
        let moved = Topology::new(hosts, roles.expect("the roles")).expect("a topology");
        let deploys = Deploys::default();
        let empty = Folds::of(None, deploys.clone(), Statuses::default());
        assert!(empty.borrow().kept(&moved).is_ok());

        let mut statuses = Statuses::default();
        statuses.insert(status(5, 1, None));
        let held = folds(&newest, &deploys, &statuses);
        assert!(held.borrow().kept(newest.payload.topology()).is_ok());
        let refusal = held.borrow().kept(&moved).expect_err("the move refused");
        assert!(
            matches!(&refusal, Error::Unreported { host, .. } if host.as_str() == "server"),
            "{refusal}"
        );
        expect_test::expect!["host `server` has not reported to the log; deploy with `server` first in `store` first, so `server` joins, then name `laptop` first in the next deploy"].assert_eq(&refusal.to_string());

        statuses.insert(Record {
            author: EndpointId::from(host(1)),
            ..status(6, 1, None)
        });
        let both = folds(&newest, &deploys, &statuses);
        assert!(both.borrow().kept(&moved).is_ok());
    }

    // A host whose build no builder is assigned builds and switches to its target itself, from the
    // declaration alone, and is pending until its `Status` names the target.
    #[test]
    fn host_without_a_builder_builds_its_target_from_the_declaration() {
        let declaration = declaration(4, 2);
        let (deploys, mut statuses) = (Deploys::default(), Statuses::default());
        statuses.insert(status(1, 1, None));
        let held = folds(&declaration, &deploys, &statuses);
        let folded = held.borrow();
        let build = declaration.payload.builds()[&laptop()].clone();
        let next = folded.next(laptop(), &toplevel(1), false);
        assert_eq!(next, Some((toplevel(2), Source::Build(build))));
        assert_eq!(folded.next(laptop(), &toplevel(2), false), None);
        assert_eq!(folded.phase(laptop()), Some(Phase::Pending));
        assert_eq!(folded.next(host(1), &toplevel(1), false), None);

        statuses.insert(status(5, 2, None));
        let held = folds(&declaration, &deploys, &statuses);
        assert_eq!(held.borrow().phase(laptop()), Some(Phase::Running));
    }

    // A switch that failed after the declaration holds until the next declaration, which tries
    // the system again; the failure is missing once per declaration.
    #[test]
    fn failed_switch_of_a_host_without_a_builder_holds_until_the_next_declaration() {
        let first = declaration(4, 2);
        let (deploys, mut statuses) = (Deploys::default(), Statuses::default());
        statuses.insert(status(1, 1, None));
        let failed = Status::new(toplevel(2), Err("failed to activate".to_owned()));
        let held = folds(&first, &deploys, &statuses);
        assert!(held.borrow().missing(laptop(), &failed));

        statuses.insert(status(5, 2, Some("failed to activate")));
        let held = folds(&first, &deploys, &statuses);
        let folded = held.borrow();
        assert_eq!(folded.next(laptop(), &toplevel(1), false), None);
        assert!(!folded.missing(laptop(), &failed));
        let failure = Failure::Switch("failed to activate".to_owned());
        assert_eq!(folded.phase(laptop()), Some(Phase::Failed(failure)));

        let second = declaration(6, 2);
        let held = folds(&second, &deploys, &statuses);
        let folded = held.borrow();
        assert!(folded.next(laptop(), &toplevel(1), false).is_some());
        assert!(folded.missing(laptop(), &failed));
        assert_eq!(folded.phase(laptop()), Some(Phase::Pending));
    }

    // A host that leads the log keeps its system while the newest declaration names another host
    // for the log, and hands the log over once that host runs the system the declaration names
    // for it.
    #[test]
    fn leader_keeps_its_system_until_the_named_host_runs_its_own() {
        let mut moved = declaration(4, 2);
        let name = |text: &str| text.parse().expect("a name");
        let roles = Roles::new(vec![name("laptop"), name("server")], vec![name("server")]);
        let hosts = BTreeMap::from([(name("server"), host(1)), (name("laptop"), laptop())]);
        let topology = Topology::new(hosts, roles.expect("the roles")).expect("a topology");
        moved.payload =
            Declaration::new(topology, moved.payload.builds().clone()).expect("a declaration");
        let (deploys, mut statuses) = (Deploys::default(), Statuses::default());
        statuses.insert(status(1, 1, None));
        let held = folds(&declaration(4, 2), &deploys, &statuses);
        let folded = held.borrow();
        assert_eq!(folded.log(), Some(host(1)));
        assert_eq!(folded.successor(host(1)), None);
        assert!(folded.next(laptop(), &toplevel(1), false).is_some());
        assert_eq!(folded.next(laptop(), &toplevel(1), true), None);
        drop(folded);

        let held = folds(&moved, &deploys, &statuses);
        let folded = held.borrow();
        assert_eq!(folded.log(), Some(laptop()));
        assert!(folded.next(laptop(), &toplevel(1), true).is_some());
        assert!(folded.next(laptop(), &toplevel(1), false).is_some());
        assert_eq!(folded.successor(host(1)), None);
        assert_eq!(folded.successor(laptop()), None);

        statuses.insert(status(5, 2, None));
        let held = folds(&moved, &deploys, &statuses);
        let folded = held.borrow();
        assert_eq!(folded.successor(host(1)), Some(laptop()));
        assert_eq!(folded.successor(laptop()), None);
    }

    // Without a declaration, nothing is due: no system to move to, nothing unbuilt or tagged, no
    // progress, and a successful status the log lacks is missing.
    #[test]
    fn folds_without_a_declaration_decide_nothing_is_due() {
        let held = Folds::of(None, Deploys::default(), Statuses::default());
        let folded = held.borrow();
        assert_eq!(folded.next(laptop(), &toplevel(1), false), None);
        assert!(folded.unbuilt(host(1)).is_empty());
        assert!(folded.tags(host(1)).is_empty());
        assert_eq!(folded.phase(laptop()), None);
        assert!(folded.progress(&Progresses::default(), laptop()).is_none());
        assert!(folded.missing(laptop(), &Status::new(toplevel(1), Ok(()))));
    }

    // The folds' waits return once the folds hold what is asked, and end with the folds.
    #[tokio::test]
    async fn folds_wait_for_a_record_and_end_with_their_folds() {
        let (declared, declarations) = watch::channel(None);
        let (deployed, deploys) = watch::channel(Deploys::default());
        let (statused, statuses) = watch::channel(Statuses::default());
        let mut held = Folds::new(declarations, deploys, statuses);
        let reported = tokio::spawn(async move {
            let mut more = Statuses::default();
            more.insert(status(1, 1, None));
            statused.send_replace(more);
            (declared, deployed)
        });
        held.wait_for(|folds| folds.running(laptop()).is_some())
            .await
            .expect("the status");
        let (declared, deployed) = reported.await.expect("the sender");
        drop((declared, deployed));
        assert!(held.changed().await.is_err());
    }
}
