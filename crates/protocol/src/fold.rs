//! [`Folds`]: the folds of the `declaration`, `deploy` and `status` topics, the newest
//! `Declaration`, [`Deploys`] and [`Statuses`]; [`Ref`], the folds borrowed, whose methods are
//! the decisions; and [`Source`], where the system a host moves to comes from. Each fold's `insert` is idempotent: a record delivered twice folds as once.
//! Each decision reads the folds and nothing else, and reads time only from records.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id};
use log::{Log, Offset, Record};
use nix::System;
use tokio::sync::watch;

use crate::closure::Closure;
use crate::declaration::{Build, Declaration, Declarations};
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

/// Where the system a host moves to comes from ([`Ref::next`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The system's closure, which the host's builder built and its `Deploy` names.
    Closure(Closure),
    /// The build the newest `Declaration` assigns no builder, which the host builds itself.
    Build(Build),
}

/// The folds of the `declaration`, `deploy` and `status` topics, each kept current by the log's
/// client: what every decision over the log reads, through [`Folds::borrow`]. Clones share the
/// folds.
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
/// let progress = folds.borrow().progress(host);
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
    /// Returns the folds `declarations`, `deploys` and `statuses`, as [`Log::fold`] returns each.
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

    /// Folds the `declaration`, `deploy` and `status` topics of `log` ([`Log::fold`]).
    ///
    /// # Errors
    ///
    /// What [`Log::fold`] returns for any of the topics.
    pub async fn fold(log: &Log) -> log::Result<Self> {
        let declarations = log.fold(Declaration::newest).await?;
        let deploys = log.fold(Deploys::insert).await?;
        let statuses = log.fold(Statuses::insert).await?;
        Ok(Folds::new(declarations, deploys, statuses))
    }

    /// Returns the folds as they stand, as [`watch::Receiver::borrow`] does: each fold stays
    /// locked while the returned value lives, so it is dropped before any wait.
    #[must_use]
    pub fn borrow(&self) -> Ref<'_> {
        Ref {
            declaration: self.declarations.borrow(),
            deploys: self.deploys.borrow(),
            statuses: self.statuses.borrow(),
        }
    }

    /// Returns once a fold changes, or has changed since this value last returned.
    ///
    /// # Errors
    ///
    /// A fold ending.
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
    /// A fold ending before `f` holds.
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
    /// ([`Declaration::names`]), or the declaration fold ends: an installation or a build of
    /// `system` is then work no host waits for.
    pub async fn undeclared(&self, system: &System) {
        let mut newest = self.declarations.clone();
        let undeclared = newest.wait_for(|newest| {
            let named = newest.as_ref().map(|newest| newest.payload.names(system));
            named != Some(true)
        });
        let _ = undeclared.await;
    }
}

/// The [`Folds`] borrowed: the newest `Declaration`, [`Deploys`] and [`Statuses`] as they stand.
/// Its methods are the decisions over the log. Each reads the newest `Declaration`, and without
/// one answers that nothing is due.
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

    /// Returns `host`'s `Deploy` for the newest `Declaration`: the newest one naming it from the
    /// builder the declaration assigns `host`.
    #[must_use]
    pub fn deploy(&self, host: Id<Host>) -> Option<&Record<Deploy>> {
        self.deploys.get(self.declaration()?, host)
    }

    /// Returns `host`'s newest successful `Status`: the system it runs.
    #[must_use]
    pub fn running(&self, host: Id<Host>) -> Option<&Record<Status>> {
        self.statuses.running(host)
    }

    /// Returns the offset of the record `host`'s switch to its target is tried from: its `Deploy`
    /// ([`Ref::deploy`]) when the newest `Declaration` assigns its build a builder, and the
    /// newest `Declaration` when the host builds its own system.
    fn tried(&self, host: Id<Host>) -> Option<Offset> {
        let declaration = self.declaration()?;
        match declaration.payload.build(host)?.builder {
            Some(_) => self.deploy(host).map(|deploy| deploy.offset),
            None => Some(declaration.offset),
        }
    }

    /// Returns `host`'s failed switch to its target, the system the newest `Declaration` names
    /// for it: its newest failed `Status` naming the target, when that is newer than the record
    /// the switch is tried from, which is its `Deploy` ([`Ref::deploy`]), or the newest
    /// `Declaration` for a host that builds its own system. A host without that record has no
    /// such failure.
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

    /// Returns the host `holder`, which leads the log, hands it over to: the host the newest
    /// `Declaration` names for the log, when that is another host and its newest successful
    /// `Status` names the system the declaration names for it. That host's process folds its own
    /// copy of the log, so the `Status` is appended once the copy holds the `Declaration`.
    #[must_use]
    pub fn successor(&self, holder: Id<Host>) -> Option<Id<Host>> {
        let named = self.log().filter(|named| *named != holder)?;
        let system = self.declaration()?.payload.build(named)?.system();
        let running = self.running(named)?;
        (running.payload.system == system).then_some(named)
    }

    /// Returns the system `host` moves to from `from`, the system it has committed, and where
    /// that system comes from: the system the newest `Declaration` names for `host`, when that is
    /// another system and the switch to it has not failed since ([`Ref::failure`]). A host that
    /// `leads` the log moves to no system while the newest `Declaration` names another host for
    /// the log: that system lacks the log's seed, and the host keeps it until it has handed the
    /// log over. A build the
    /// declaration assigns a builder comes as the closure of its successful `Deploy`
    /// ([`Ref::deploy`]), and is not due before it; a build it assigns none, as a Mac's, is built
    /// by the host itself. A newer `Deploy`, or for a host that builds its own system a newer
    /// `Declaration`, therefore tries a failed system again, and a host that runs its target
    /// without having committed it, as one whose switch was cut short, switches to it again.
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

    /// Returns whether the log is missing `status` from `host`: for a successful switch, its
    /// newest successful `Status` names another system; for a failed one, the log holds no failed
    /// switch of `host` to that system newer than the record the switch was tried from, which is
    /// the host's `Deploy` ([`Ref::deploy`]), or the newest `Declaration` for a host that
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
    /// that has no `Deploy` for that declaration, successful or failed, with the host's build, in
    /// the order of the hosts' ids.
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
        Folds::new(
            watch::channel(Some(declaration.clone())).1,
            watch::channel(deploys.clone()).1,
            watch::channel(statuses.clone()).1,
        )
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
        assert_eq!(folded.progress(laptop()), Some(Progress::Pending));
        assert_eq!(folded.next(host(1), &toplevel(1), false), None);

        statuses.insert(status(5, 2, None));
        let held = folds(&declaration, &deploys, &statuses);
        assert_eq!(held.borrow().progress(laptop()), Some(Progress::Running));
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
        assert_eq!(folded.progress(laptop()), Some(Progress::Failed(failure)));

        let second = declaration(6, 2);
        let held = folds(&second, &deploys, &statuses);
        let folded = held.borrow();
        assert!(folded.next(laptop(), &toplevel(1), false).is_some());
        assert!(folded.missing(laptop(), &failed));
        assert_eq!(folded.progress(laptop()), Some(Progress::Pending));
    }

    // A host that leads the log keeps its system while the newest declaration names another host
    // for the log, and hands the log over once that host runs the system the declaration names
    // for it.
    #[test]
    fn leader_keeps_its_system_until_the_named_host_runs_its_own() {
        let mut moved = declaration(4, 2);
        let name = |text: &str| text.parse().expect("a name");
        let roles = Roles::new(name("laptop"), vec![name("server")], vec![name("server")]);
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
        let (_declared, declarations) = watch::channel(None);
        let (_deployed, deploys) = watch::channel(Deploys::default());
        let (_statused, statuses) = watch::channel(Statuses::default());
        let held = Folds::new(declarations, deploys, statuses);
        let folded = held.borrow();
        assert_eq!(folded.next(laptop(), &toplevel(1), false), None);
        assert!(folded.unbuilt(host(1)).is_empty());
        assert!(folded.tags(host(1)).is_empty());
        assert_eq!(folded.progress(laptop()), None);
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
