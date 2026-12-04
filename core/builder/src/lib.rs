//! `locket-builder`, the core's unit `builder` ([`Builder`]): it runs the locket's build jobs
//! ([`control::job`](client::control::job)) of its host's platform, on a NixOS host under systemd
//! and on a Mac under launchd.
//!
//! [`Builder::run`] folds the `declaration`, `job` and `run` topics. The builder's platform is its
//! host's, as the newest `Declaration` names it. It runs up to its bound of jobs at once, nix's
//! `max-jobs`: first each job it took and has yet to finish, then the oldest open job of its
//! platform, which it takes by appending a `Taken` run conditional on the `run` topic's newest
//! record, so of builders racing for a job one takes it.
//!
//! For each target, in order, it installs the `.drv` file's closure from the topology's providers
//! and the job's submitter, unless nix's store holds the output or the `.drv` file, and builds it
//! through the nix daemon, writing the build log to a file of the job. While a target builds it
//! appends `Progress` runs, at once and then at most every two seconds: nix's count of the target's
//! derivations built and the newest line of its build log. It then adds the log and each output's
//! closure to its blob store, appends the `Finished` run, and holds them for
//! `client::blob::UNNAMED` ([`client::blob::Store::keep_unnamed`]) while the store hosts fetch
//! what the run names. A job withdrawn while it runs finishes with the withdrawal; a job whose
//! `.drv` closure no provider serves finishes failed with that cause.
//!
//! The builder's directory holds a directory per running job: its log, and its outputs' links,
//! which root each output in nix's store until its closure is added.

mod error;

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::io::Write as _;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use client::Client;
use client::control::job::{self, Job, Jobs, Run, Runs, State, Target};
use client::control::{Closure, Counts, Declaration, Declarations};
use client::identity::{EndpointId, Report, file};
use client::log::{Batch, Offset, Record};
use client::net::Backoff;
use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use iroh_blobs::api::TempTag;
use nix::{Building, Daemon, Platform, StorePath};
use tokio::sync::watch;
use tracing::{debug, info, warn};

pub use crate::error::{Error, Result};

/// The longest the nix daemon takes to accept a connection or answer a query.
const DAEMON: Duration = Duration::from_mins(1);

/// The longest one derivation takes to build.
const BUILD: Duration = Duration::from_hours(6);

/// The least time between two `Progress` runs of a job.
const PERIOD: Duration = Duration::from_secs(2);

/// The first and longest wait before a transient failure is tried again.
const BACKOFF: (Duration, Duration) = (Duration::from_secs(1), Duration::from_mins(5));

/// The core's unit `builder`: its client, the directory of its running jobs' files, the socket of
/// the nix daemon it builds through, and how many jobs it runs at once.
///
/// # Examples
///
/// ```no_run
/// use std::num::NonZeroUsize;
///
/// use builder::Builder;
/// use client::Client;
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let max_jobs = nix::Config::show().await?.max_jobs();
/// let jobs = NonZeroUsize::new(max_jobs).unwrap_or(NonZeroUsize::MIN);
/// let client = Client::from_systemd()?.blobs("/var/lib/locket-builder/blobs").connect().await?;
/// Builder::new(client, "/var/lib/locket-builder/jobs", jobs).run().await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Builder {
    client: Client,
    dir: PathBuf,
    nix: PathBuf,
    jobs: NonZeroUsize,
}

impl Builder {
    /// Returns the builder of `client`, running up to `jobs` jobs at once with their files in
    /// `dir`, building through the nix daemon at [`Daemon::SOCKET`].
    pub fn new(client: Client, dir: impl Into<PathBuf>, jobs: NonZeroUsize) -> Builder {
        Builder {
            client,
            dir: dir.into(),
            nix: PathBuf::from(Daemon::SOCKET),
            jobs,
        }
    }

    /// Builds through the nix daemon at `socket`.
    #[must_use]
    pub fn nix(self, socket: impl Into<PathBuf>) -> Builder {
        Builder {
            nix: socket.into(),
            ..self
        }
    }

    /// Runs the jobs of the builder's platform, up to its bound at once, until the newest
    /// `Declaration` no longer names the unit ([`Client::closed`]). A transient failure ends the
    /// jobs running, which are tried again after a wait doubling from a second to five minutes.
    ///
    /// # Errors
    ///
    /// The first failure that is not transient ([`Error::is_transient`]).
    pub async fn run(&self) -> Result<()> {
        let mut backoff = Backoff::new(BACKOFF.0, BACKOFF.1);
        loop {
            let ran = tokio::select! {
                () = self.client.closed() => return Ok(()),
                ran = self.jobs(&mut backoff) => ran,
            };
            let Err(error) = ran;
            if !error.is_transient() {
                return Err(error);
            }
            let wait = backoff.next();
            warn!(error = %Report::new(&error), ?wait, "failed to run jobs");
            tokio::time::sleep(wait).await;
        }
    }

    /// Runs each job the folds give the builder, up to its bound at once, and waits for the
    /// next, resetting `backoff` after each job it finishes.
    async fn jobs(&self, backoff: &mut Backoff) -> Result<Infallible> {
        let log = self.client.log();
        let mut declarations = log.fold(Declaration::newest).await.map_err(Error::Fold)?;
        let mut jobs = log.fold(Jobs::insert).await.map_err(Error::Fold)?;
        let mut runs = log.fold(Runs::insert).await.map_err(Error::Fold)?;
        clear(&self.dir).map_err(Error::Files)?;
        let mut running = FuturesUnordered::new();
        let mut held = BTreeSet::new();
        loop {
            if running.len() < self.jobs.get()
                && let Some(platform) = self.platform(&declarations)
                && let Some((record, targets)) = self.next(platform, &jobs, &runs, &held).await?
            {
                held.insert(record.offset);
                running.push(self.job(record, targets, jobs.clone(), runs.clone()));
                continue;
            }
            tokio::select! {
                Some(finished) = running.next() => {
                    held.remove(&finished?);
                    backoff.reset();
                }
                changed = declarations.changed() => changed.map_err(|_| Error::Ended)?,
                changed = jobs.changed() => changed.map_err(|_| Error::Ended)?,
                changed = runs.changed() => changed.map_err(|_| Error::Ended)?,
            }
        }
    }

    /// Returns the builder's platform: its host's, as the newest `Declaration` of `declarations`
    /// names it; `None` while it names none.
    fn platform(&self, declarations: &Declarations) -> Option<Platform> {
        let own = self.client.endpoint().id();
        let newest = declarations.borrow();
        let declaration = &newest.as_ref()?.payload;
        let unit = declaration.topology().unit(&own)?;
        Some(declaration.build(unit.host)?.platform)
    }

    /// Returns the job to run next: one the builder took and has yet to finish, else the oldest
    /// open job of `platform`, which it takes; neither `running` here. `None` when there is
    /// neither, or another builder's take came first.
    ///
    /// The oldest open job may be one `running` here whose take `runs` has yet to hold: taking
    /// it again would be answered as the same take delivered again.
    async fn next(
        &self,
        platform: Platform,
        jobs: &watch::Receiver<Jobs>,
        runs: &watch::Receiver<Runs>,
        running: &BTreeSet<Offset>,
    ) -> Result<Option<(Record<Job>, Vec<Target>)>> {
        let own = self.client.endpoint().id();
        let (taken, newest) = {
            let (jobs, runs) = (jobs.borrow(), runs.borrow());
            let mut held = job::held(&jobs, &runs, own).into_iter();
            if let Some((record, targets)) =
                held.find(|(record, _)| !running.contains(&record.offset))
            {
                return Ok(Some((record.clone(), targets.to_vec())));
            }
            let next = job::next(&jobs, &runs, platform);
            let next = next.filter(|(record, _)| !running.contains(&record.offset));
            let next = next.map(|(record, targets)| (record.clone(), targets.to_vec()));
            (next, runs.newest())
        };
        let Some((record, targets)) = taken else {
            return Ok(None);
        };
        let job = record.offset;
        let run = Run {
            job,
            state: State::Taken,
        };
        let writer = self.client.log().writer();
        match writer.commit(Batch::new().put_after(&run, newest)).await {
            Ok(_) => {
                info!(%job, "took the job");
                Ok(Some((record, targets)))
            }
            Err(client::log::Error::Conflict { .. }) => Ok(None),
            Err(source) => Err(Error::Append { job, source }),
        }
    }

    /// Runs the job `record` of `targets`, appends its `Finished` run, holds the blobs the run
    /// names for the store hosts, and returns the job's offset once `runs` holds the run.
    async fn job(
        &self,
        record: Record<Job>,
        targets: Vec<Target>,
        jobs: watch::Receiver<Jobs>,
        mut runs: watch::Receiver<Runs>,
    ) -> Result<Offset> {
        let job = record.offset;
        let dir = self.dir.join(job.to_string());
        let (state, held) = self.build(&record, &targets, &jobs, &dir).await?;
        let run = Run { job, state };
        let appended = self
            .client
            .log()
            .writer()
            .commit(Batch::new().put(&run))
            .await;
        let offset = appended
            .map_err(|source| Error::Append { job, source })?
            .start;
        info!(%job, %offset, "finished the job");
        for held in held {
            self.client.blobs().keep_unnamed(held);
        }
        fs_err::remove_dir_all(&dir).map_err(Error::Files)?;
        let finished =
            runs.wait_for(|runs| runs.get(job).is_some_and(|taken| taken.finished.is_some()));
        finished.await.map_err(|_| Error::Ended)?;
        Ok(job)
    }

    /// Builds each of `targets` of the job `record`, its files in `dir`, and returns its
    /// `Finished` state with the temporary tags holding the blobs it names. The job's withdrawal
    /// ends the build.
    async fn build(
        &self,
        record: &Record<Job>,
        targets: &[Target],
        jobs: &watch::Receiver<Jobs>,
        dir: &Path,
    ) -> Result<(State, Vec<TempTag>)> {
        let job = record.offset;
        fs_err::create_dir_all(dir).map_err(Error::Files)?;
        let providers: Vec<EndpointId> = {
            let topology = self.client.topology();
            let providers = topology.borrow().providers();
            providers.into_iter().chain([record.author]).collect()
        };
        let mut daemon = self.daemon().await?;
        let path = dir.join("log");
        let file = fs_err::File::create(&path).map_err(Error::Files)?;
        let mut file = std::io::BufWriter::new(file);
        let (progress, reported) = watch::channel(State::Taken);
        let building = async {
            let mut built = Vec::new();
            for (index, target) in targets.iter().enumerate() {
                let out_link = dir.join(index.to_string());
                let (mut counts, mut newest) = (Counts { done: 0, total: 0 }, None);
                let building = |building| {
                    match building {
                        Building::Progress(builds) => {
                            counts = Counts {
                                done: builds.done,
                                total: builds.expected,
                            };
                        }
                        Building::Line(line) => {
                            // A line the file fails to take is left out of the log, not the build.
                            let _ = writeln!(file, "{line}");
                            newest = Some(line);
                        }
                    }
                    progress.send_replace(State::Progress {
                        target: index,
                        counts,
                        line: newest.clone(),
                    });
                };
                let building = self.target(target, &providers, &mut daemon, &out_link, building);
                let mut jobs = jobs.clone();
                let withdrawn = jobs.wait_for(|jobs| jobs.is_withdrawn(job));
                let built_one = tokio::select! {
                    built = building => built?,
                    _ = withdrawn => Err(String::from("withdrawn by its submitter")),
                };
                match built_one {
                    Ok(output) => built.push(output),
                    Err(error) => return Ok((built, Some(error))),
                }
            }
            Ok((built, None))
        };
        let (built, failure) = tokio::select! {
            built = building => built?,
            never = self.report(job, reported) => match never {},
        };
        file.flush().map_err(Error::Files)?;
        drop(file);
        let blobs = self.client.blobs();
        let held = blobs.add_path(&path).temp_tag().await;
        let held = held.map_err(|source| Error::Store(client::blob::Error::from(source)))?;
        let log = held.hash();
        let mut tags = vec![held];
        let result = match failure {
            Some(error) => Err(error),
            None => self.add(&built, &mut daemon, &mut tags).await?,
        };
        Ok((State::Finished { log, result }, tags))
    }

    /// Appends each state `reported` sends as a run of the job at `job`: at once, then at most
    /// every [`PERIOD`], the newest state alone. A run the log fails to take is dropped, as the
    /// next supersedes it. Runs until dropped with the build that holds the sender.
    async fn report(&self, job: Offset, mut reported: watch::Receiver<State>) -> Infallible {
        let writer = self.client.log().writer();
        loop {
            let changed = reported.changed().await;
            changed.expect("the build holding the sender outlives its report");
            let state = reported.borrow_and_update().clone();
            if let Err(error) = writer.commit(Batch::new().put(&Run { job, state })).await {
                debug!(%job, error = %Report::new(&error), "dropped progress the log did not take");
            }
            tokio::time::sleep(PERIOD).await;
        }
    }

    /// Installs `target`'s `.drv` closure from `providers` unless nix's store holds its output
    /// or its `.drv` file, and builds the output, rooted at `out_link`, calling `building` with
    /// each progress of the build. Returns inside `Ok` the failure the job's run records: the
    /// closure no provider serves or one that is wrong, nix reporting the build failed, and the
    /// build outlasting [`BUILD`].
    async fn target(
        &self,
        target: &Target,
        providers: &[EndpointId],
        daemon: &mut Daemon,
        out_link: &Path,
        building: impl FnMut(Building),
    ) -> Result<Result<StorePath, String>> {
        let derivation = &target.derivation;
        let held = held(daemon, derivation.out_path()).await?
            || held(daemon, derivation.drv_path()).await?;
        if !held {
            let endpoint = self.client.endpoint();
            let providers = providers.iter().copied();
            let installed =
                closure::install(target.closure, None, endpoint, providers, daemon, |_, _| {});
            match installed.await {
                Ok(()) => {}
                Err(error @ closure::Error::Unserved { .. }) => {
                    return Ok(Err(Report::new(&error).to_string()));
                }
                Err(error) if error.is_transient() => return Err(Error::Install(error)),
                Err(error) => return Ok(Err(Report::new(&error).to_string())),
            }
        }
        let built = derivation.build(daemon, out_link, building);
        match tokio::time::timeout(BUILD, built).await {
            Ok(Ok(built)) => Ok(Ok(built)),
            Ok(Err(error @ nix::Error::Build { .. })) => Ok(Err(Report::new(&error).to_string())),
            Ok(Err(error)) => Err(Error::Nix(error)),
            Err(_) => Ok(Err(format!(
                "timed out building `{}` after {BUILD:?}",
                derivation.out_path()
            ))),
        }
    }

    /// Adds the closure of each of `outputs` to the blob store, pushing onto `tags` the temporary
    /// tag holding each, and returns the closures, or why one failed to add.
    async fn add(
        &self,
        outputs: &[StorePath],
        daemon: &mut Daemon,
        tags: &mut Vec<TempTag>,
    ) -> Result<Result<Vec<Closure>, String>> {
        let mut closures = Vec::new();
        for output in outputs {
            match closure::add(self.client.blobs(), output, daemon).await {
                Ok((closure, held)) => {
                    closures.push(closure);
                    tags.push(held);
                }
                Err(error) if error.is_transient() => return Err(Error::Install(error)),
                Err(error) => {
                    let error = Report::new(&error);
                    return Ok(Err(format!(
                        "failed to add `{output}` to the blob store: {error}"
                    )));
                }
            }
        }
        Ok(Ok(closures))
    }

    /// Connects to the nix daemon.
    async fn daemon(&self) -> Result<Daemon> {
        let connected = tokio::time::timeout(DAEMON, Daemon::connect(&self.nix)).await;
        connected
            .map_err(|_| Error::Timeout(DAEMON))?
            .map_err(Error::Nix)
    }
}

/// Returns whether `daemon`'s store holds `store_path`.
async fn held(daemon: &mut Daemon, store_path: &StorePath) -> Result<bool> {
    let held = tokio::time::timeout(DAEMON, daemon.query_path_info(store_path)).await;
    Ok(held
        .map_err(|_| Error::Timeout(DAEMON))?
        .map_err(Error::Nix)?
        .is_some())
}

/// Empties `dir`, which holds a directory of files per running job: its log and its outputs'
/// links.
fn clear(dir: &Path) -> std::io::Result<()> {
    file::optional(fs_err::remove_dir_all(dir))?;
    fs_err::create_dir_all(dir)
}

#[cfg(test)]
mod tests;
