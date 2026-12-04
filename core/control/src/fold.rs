//! [`Folds`] of the `declaration`, `job`, `run` and `status` topics, and [`Ref`], whose methods
//! are the decisions; [`Progresses`], the `progress` topic folded, which decides nothing.
//!
//! Each fold's `insert` is idempotent: a record delivered twice folds as once. Each decision reads
//! the folds alone, and time only from records.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id};
use log::{Log, Offset, Payload as _, Record};
use nix::{Platform, System};
use tokio::sync::watch;

use crate::closure::Closure;
use crate::declaration::{Declaration, Declarations};
use crate::error::{Error, Result};
use crate::job::{self, Building, Job, Jobs, Run, Runs, Target};
use crate::progress::{Progress, Stage};
use crate::status::Status;
use crate::topology::Topology;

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

/// The `progress` topic folded per host: of the host's own `Progress` records, those naming the
/// newest declaration any of them names, the furthest: the one at the latest stage, and of those
/// the newest.
///
/// The furthest stands while a record of an earlier stage arrives after it, as one appended late
/// or a stage tried again. A record naming a declaration at or after its own offset, which it
/// cannot have been made from, changes nothing. It is not one of the [`Folds`]: a reader folds it
/// alone and reads it through [`Ref::progress`].
#[derive(Debug, Clone, Default)]
pub struct Progresses(BTreeMap<Id<Host>, Record<Progress>>);

impl Progresses {
    /// Folds `record` in, keyed by the host it reports on, if the host appended it.
    pub fn insert(&mut self, record: Record<Progress>) {
        let (host, declaration) = (record.payload.host, record.payload.declaration);
        if record.author != EndpointId::from(host) || declaration >= record.offset {
            return;
        }
        let rank = |record: &Record<Progress>| (record.payload.declaration, furthest(record));
        match self.0.entry(host) {
            Entry::Vacant(vacant) => {
                vacant.insert(record);
            }
            Entry::Occupied(mut held) if rank(held.get()) < rank(&record) => {
                held.insert(record);
            }
            Entry::Occupied(_) => {}
        }
    }

    /// Returns `host`'s furthest `Progress` for `declaration`.
    #[must_use]
    pub fn get(
        &self,
        declaration: &Record<Declaration>,
        host: Id<Host>,
    ) -> Option<&Record<Progress>> {
        let held = self.0.get(&host)?;
        (held.payload.declaration == declaration.offset).then_some(held)
    }
}

/// Returns the order of `record` among one host's `Progress`: by stage, then by offset.
fn furthest(record: &Record<Progress>) -> (Stage, Offset) {
    (record.payload.stage, record.offset)
}

/// The folds of the `declaration`, `job`, `run` and `status` topics, kept current by the log's
/// client.
///
/// Every decision reads them through [`Folds::borrow`]. Clones share the folds.
///
/// # Examples
///
/// ```no_run
/// use identity::{Host, Id};
/// use log::Log;
/// use control::Folds;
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
    jobs: watch::Receiver<Jobs>,
    runs: watch::Receiver<Runs>,
    statuses: watch::Receiver<Statuses>,
}

impl Folds {
    /// Returns the folds `declarations`, `jobs`, `runs` and `statuses`, each from [`Log::fold`].
    #[must_use]
    pub fn new(
        declarations: Declarations,
        jobs: watch::Receiver<Jobs>,
        runs: watch::Receiver<Runs>,
        statuses: watch::Receiver<Statuses>,
    ) -> Self {
        Folds {
            declarations,
            jobs,
            runs,
            statuses,
        }
    }

    /// Returns folds that hold `declaration`, `jobs`, `runs` and `statuses` and never change: a
    /// wait on them ends at once.
    #[cfg(any(test, feature = "test-utils"))]
    #[must_use]
    pub fn of(
        declaration: Option<Record<Declaration>>,
        jobs: Jobs,
        runs: Runs,
        statuses: Statuses,
    ) -> Self {
        Folds::new(
            watch::channel(declaration).1,
            watch::channel(jobs).1,
            watch::channel(runs).1,
            watch::channel(statuses).1,
        )
    }

    /// Folds the `declaration`, `job`, `run` and `status` topics of `log` ([`Log::fold`]).
    ///
    /// # Errors
    ///
    /// The errors of [`Log::fold`].
    pub async fn fold(log: &Log) -> log::Result<Self> {
        let (declarations, jobs, runs, statuses) = tokio::try_join!(
            log.fold(Declaration::newest),
            log.fold(Jobs::insert),
            log.fold(Runs::insert),
            log.fold(Statuses::insert),
        )?;
        Ok(Folds::new(declarations, jobs, runs, statuses))
    }

    /// Returns the folds as they stand, as [`watch::Receiver::borrow`] does.
    ///
    /// Each fold stays locked while the value lives, so drop it before any wait.
    #[must_use]
    pub fn borrow(&self) -> Ref<'_> {
        Ref {
            declaration: self.declarations.borrow(),
            jobs: self.jobs.borrow(),
            runs: self.runs.borrow(),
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
            changed = self.jobs.changed() => changed,
            changed = self.runs.changed() => changed,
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
    jobs: watch::Ref<'a, Jobs>,
    runs: watch::Ref<'a, Runs>,
    statuses: watch::Ref<'a, Statuses>,
}

impl Ref<'_> {
    /// Returns the newest `Declaration`.
    #[must_use]
    pub fn declaration(&self) -> Option<&Record<Declaration>> {
        self.declaration.as_ref()
    }

    /// Returns the `job` topic's fold.
    #[must_use]
    pub fn jobs(&self) -> &Jobs {
        &self.jobs
    }

    /// Returns the `run` topic's fold.
    #[must_use]
    pub fn runs(&self) -> &Runs {
        &self.runs
    }

    /// Returns the `status` topic's fold.
    #[must_use]
    pub fn statuses(&self) -> &Statuses {
        &self.statuses
    }

    /// Refuses `declared`, the topology a new `Declaration` gives the hosts, when it names first
    /// in `store` another host than the newest `Declaration` does, and that host is no store host
    /// of the newest `Declaration`: a store host follows the log, so it leads once it holds the
    /// `Declaration`. Without a `Declaration`, nothing is refused.
    ///
    /// # Errors
    ///
    /// [`Error::Unreplicated`] naming the host.
    pub fn kept(&self, declared: &Topology) -> Result<()> {
        let Some(newest) = self.declaration() else {
            return Ok(());
        };
        let holding = newest.payload.topology();
        let named = declared.roles().log();
        let stored = holding
            .hosts()
            .get(named)
            .is_some_and(|id| holding.stores(*id));
        if holding.roles().log() == named || stored {
            Ok(())
        } else {
            Err(Error::Unreplicated {
                host: named.clone(),
            })
        }
    }

    /// Returns where the build of the system the newest `Declaration` names for `host` stands
    /// ([`job::building`]), or `None` if no job targets it.
    #[must_use]
    pub fn build(&self, host: Id<Host>) -> Option<Building<'_>> {
        let build = self.declaration()?.payload.build(host)?;
        job::building(&self.jobs, &self.runs, build.drv_path())
    }

    /// Returns how far `host`'s way to the system the newest `Declaration` names for it has come:
    /// while a builder runs its build, the build's counts as the run reports them
    /// ([`Building::Running`]); otherwise its furthest `Progress` toward that declaration
    /// ([`Progresses::get`]); none once its newest successful `Status` names the system.
    ///
    /// A `Progress` toward an older declaration is ignored. A failed switch leaves the `Progress`
    /// of the stage it stopped at.
    #[must_use]
    pub fn progress(&self, progresses: &Progresses, host: Id<Host>) -> Option<Progress> {
        let declaration = self.declaration()?;
        let system = declaration.payload.build(host)?.system();
        let runs = self.running(host);
        if runs.is_some_and(|status| status.payload.system == system) {
            return None;
        }
        if let Some(Building::Running { counts, .. }) = self.build(host) {
            return Some(Progress {
                host,
                declaration: declaration.offset,
                stage: Stage::Build,
                counts,
            });
        }
        let reported = progresses.get(declaration, host);
        reported.map(|record| record.payload.clone())
    }

    /// Returns `host`'s newest successful `Status`: the system it runs.
    #[must_use]
    pub fn running(&self, host: Id<Host>) -> Option<&Record<Status>> {
        self.statuses.running(host)
    }

    /// Returns the offset of the record `host`'s switch to its target is tried from: the newest
    /// `Declaration`, or the run that built the target if it is newer; none before a run built
    /// the target.
    fn tried(&self, host: Id<Host>) -> Option<Offset> {
        let declared = self.declaration()?.offset;
        match self.build(host)? {
            Building::Built { run, .. } => Some(run.offset.max(declared)),
            _ => None,
        }
    }

    /// Returns `host`'s failed switch to its target, the system the newest `Declaration` names
    /// for it.
    ///
    /// A failure is the newest failed `Status` naming the target that is newer than the record the
    /// switch is tried from: the newest `Declaration`, or the run that built the target if newer.
    /// Without a run, a host has no failure.
    #[must_use]
    pub fn failure(&self, host: Id<Host>) -> Option<&Record<Status>> {
        let system = self.declaration()?.payload.build(host)?.system();
        self.statuses.failure(host, &system, self.tried(host)?)
    }

    /// Returns the system `host` moves to from its committed system `from`, and its closure.
    ///
    /// The target is the system the newest `Declaration` names for `host`, if it differs from
    /// `from` and its switch has not failed ([`Ref::failure`]). It comes as the closure a run
    /// built ([`Ref::build`]) and is not due before.
    ///
    /// A newer `Declaration`, or a newer run that builds the target, retries a failed system; a
    /// host running its target uncommitted, as after an interrupted switch, switches again.
    #[must_use]
    pub fn next(&self, host: Id<Host>, from: &System) -> Option<(System, Closure)> {
        let build = self.declaration()?.payload.build(host)?;
        let system = build.system();
        if system == *from || self.failure(host).is_some() {
            return None;
        }
        match self.build(host)? {
            Building::Built { closure, .. } => Some((system, closure)),
            _ => None,
        }
    }

    /// Returns whether the log lacks `status` from `host`.
    ///
    /// A successful status is missing unless the host's newest successful `Status` names its
    /// system. A failed one is missing unless the log holds a failed switch to its system: newer
    /// than the record the switch is tried from (see [`Ref::failure`]) if the newest `Declaration`
    /// names that system for the host, and any otherwise. A failure reported once therefore holds
    /// until the next `Declaration` or the next run that builds its system.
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

    /// Returns the jobs `locket deploy` submits with `declared`, the `Declaration` it appends:
    /// one per platform, of each build no job has built, queued or runs, in the order of the
    /// hosts' ids. A build whose newest job failed is submitted again.
    #[must_use]
    pub fn unbuilt(&self, declared: &Declaration) -> Vec<Job> {
        let mut targets: BTreeMap<Platform, Vec<Target>> = BTreeMap::new();
        let mut submitted = BTreeSet::new();
        for build in declared.builds().values() {
            if !submitted.insert(build.drv_path()) {
                continue;
            }
            let building = job::building(&self.jobs, &self.runs, build.drv_path());
            if matches!(building, None | Some(Building::Failed { .. })) {
                targets
                    .entry(build.platform)
                    .or_default()
                    .push(build.target());
            }
        }
        let jobs = targets.into_iter();
        jobs.map(|(platform, targets)| Job::Submitted { platform, targets })
            .collect()
    }

    /// Returns what the core's records name for the store hosts to keep: of each host of the
    /// newest `Declaration`, its build's closure, under `declaration` by the host's id and
    /// provided by the operator that appended it, and the closure a run built of it
    /// ([`Ref::build`]), under `run` by the host's id and provided by the builder.
    #[must_use]
    pub fn blobs(&self) -> blob::Kept {
        let mut kept = blob::Kept::default();
        let Some(declaration) = self.declaration() else {
            return kept;
        };
        for (host, build) in declaration.payload.builds() {
            let key = host.to_string();
            let (closure, author) = (build.closure.content(), declaration.author);
            kept.insert(Declaration::TOPIC, key.clone(), closure, author);
            if let Some(Building::Built { run, closure }) = self.build(*host) {
                kept.insert(Run::TOPIC, key, closure.content(), run.author);
            }
        }
        kept
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use identity::SecretKey;
    use nix::test_utils::{derivation, system};

    use super::*;
    use crate::declaration::Build;
    use crate::grant::{Grant, Unit};
    use crate::job::State;
    use crate::topology::{Roles, Topology};

    /// The id of the host whose endpoint key is 32 bytes of `seed`.
    fn host(seed: u8) -> Id<Host> {
        let endpoint = SecretKey::from_bytes(&[seed; 32]).public();
        endpoint.to_string().parse().expect("an id")
    }

    /// The darwin host, which runs the builder of its platform.
    fn laptop() -> Id<Host> {
        host(2)
    }

    /// The laptop's unit `builder`.
    fn builder() -> Unit {
        let endpoint = SecretKey::from_bytes(&[3; 32]).public();
        Unit {
            host: laptop(),
            name: Unit::BUILDER.parse().expect("a name"),
            id: endpoint.to_string().parse().expect("an id"),
            grant: Grant::default(),
        }
    }

    /// The record of `payload` at `offset` by `author`.
    fn record<T>(offset: u64, author: EndpointId, payload: T) -> Record<T> {
        Record {
            offset: Offset::from(offset),
            time: "2026-12-01T09:00:00Z".parse().expect("a time"),
            author,
            payload,
        }
    }

    /// The toplevel of the darwin system of generation `generation`.
    fn toplevel(generation: u8) -> System {
        let digest = format!("{generation:0>32}");
        let path = format!("/nix/store/{digest}-darwin-system-26.11");
        system(path.parse().expect("a store path"))
    }

    /// The declaration at `offset` of `server`, the store host, and the laptop, running its
    /// builder, with the laptop's build of generation `generation`.
    fn declaration(offset: u64, generation: u8) -> Record<Declaration> {
        let name = |text: &str| text.parse().expect("a name");
        let roles = Roles::new(vec![name("server")]);
        let hosts = BTreeMap::from([(name("server"), host(1)), (name("laptop"), laptop())]);
        let topology = Topology::new(hosts, roles.expect("the roles"), vec![builder()]);
        let out_path = toplevel(generation).store_path().clone();
        let drv_path = format!("{out_path}.drv").parse().expect("a store path");
        let build = Build {
            derivation: derivation(drv_path, out_path),
            closure: [generation; 32].into(),
            platform: Platform::Aarch64Darwin,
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

    /// Returns the folds holding `declaration`, `statuses`, and the job and runs by which the
    /// laptop's builder built the laptop's system.
    fn folds(declaration: &Record<Declaration>, statuses: &Statuses) -> Folds {
        let build = declaration
            .payload
            .build(laptop())
            .expect("the laptop's build");
        let operator = SecretKey::from_bytes(&[9; 32]).public();
        let submitted = Job::Submitted {
            platform: build.platform,
            targets: vec![build.target()],
        };
        let mut jobs = Jobs::default();
        jobs.insert(record(0, operator, submitted));
        let finished = State::Finished {
            log: iroh_blobs::Hash::new(b"log"),
            result: Ok(vec![[0xb0; 32].into()]),
        };
        let mut runs = Runs::default();
        for (offset, state) in [(2, State::Taken), (3, finished)] {
            let run = Run {
                job: Offset::from(0),
                state,
            };
            runs.insert(record(offset, EndpointId::from(builder().id), run));
        }
        Folds::of(Some(declaration.clone()), jobs, runs, statuses.clone())
    }

    // A declaration that names another host first in `store` is refused unless that host is a
    // store host of the newest declaration. The same first host, and a log without a
    // declaration, refuse nothing.
    #[test]
    fn a_move_of_the_log_takes_a_store_host() {
        let name = |text: &str| text.parse::<identity::Name>().expect("a name");
        let hosts = BTreeMap::from([(name("server"), host(1)), (name("laptop"), laptop())]);
        let topology = |store: &[&str]| {
            let roles = Roles::new(store.iter().map(|host| name(host)).collect());
            Topology::new(hosts.clone(), roles.expect("the roles"), vec![builder()])
                .expect("a topology")
        };
        let moved = topology(&["laptop", "server"]);
        let empty = Folds::of(None, Jobs::default(), Runs::default(), Statuses::default());
        empty
            .borrow()
            .kept(&moved)
            .expect("a log without a declaration");

        let newest = declaration(4, 2);
        let unstored = folds(&newest, &Statuses::default());
        unstored
            .borrow()
            .kept(newest.payload.topology())
            .expect("the same first host");
        let refusal = unstored
            .borrow()
            .kept(&moved)
            .expect_err("the move refused");
        assert!(
            matches!(&refusal, Error::Unreplicated { host } if host.as_str() == "laptop"),
            "{refusal}"
        );

        let mut stored = declaration(4, 2);
        let builds = stored.payload.builds().clone();
        stored.payload =
            Declaration::new(topology(&["server", "laptop"]), builds).expect("a declaration");
        let stored = folds(&stored, &Statuses::default());
        stored
            .borrow()
            .kept(&moved)
            .expect("a move to a store host");
    }

    // Without a declaration, nothing is due: no system to move to, nothing unbuilt or tagged, no
    // progress, and a successful status the log lacks is missing.
    #[test]
    fn folds_without_a_declaration_decide_nothing_is_due() {
        let held = Folds::of(None, Jobs::default(), Runs::default(), Statuses::default());
        let folded = held.borrow();
        assert_eq!(folded.next(laptop(), &toplevel(1)), None);
        assert!(folded.blobs().is_empty());
        assert_eq!(folded.phase(laptop()), None);
        assert!(folded.progress(&Progresses::default(), laptop()).is_none());
        assert!(folded.missing(laptop(), &Status::new(toplevel(1), Ok(()))));
    }

    // The folds' waits return once the folds hold what is asked, and end with the folds.
    #[tokio::test]
    async fn folds_wait_for_a_record_and_end_with_their_folds() {
        let (declared, declarations) = watch::channel(None);
        let (submitted, jobs) = watch::channel(Jobs::default());
        let (ran, runs) = watch::channel(Runs::default());
        let (statused, statuses) = watch::channel(Statuses::default());
        let mut held = Folds::new(declarations, jobs, runs, statuses);
        let reported = tokio::spawn(async move {
            let mut more = Statuses::default();
            more.insert(status(1, 1, None));
            statused.send_replace(more);
            (declared, submitted, ran)
        });
        held.wait_for(|folds| folds.running(laptop()).is_some())
            .await
            .expect("the status");
        drop(reported.await.expect("the senders"));
        assert!(held.changed().await.is_err());
    }
}
