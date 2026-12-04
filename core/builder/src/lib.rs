//! `locket-builder`: the core's unit `builder` ([`Builder`]), which runs the locket's build jobs
//! of its host's platform ([`control::job`]), on a NixOS host under systemd and on a Mac under
//! launchd.
//!
//! The builder folds the `declaration`, `job` and `run` topics. Its platform is its host's, as the
//! newest `Declaration` names it, by which `control` matches jobs to builders. It runs again each
//! job it took and has yet to finish, then takes the oldest open job of its platform, appending its `Taken` run conditional
//! on the `run` topic's newest record: of builders racing for a job one takes it, and a conflict
//! sends the others back to the folds. For each target it installs the `.drv` file's closure from
//! the topology's providers and the job's submitter into nix's store, unless the store holds the
//! output or the `.drv` file, and builds it through the nix daemon, writing each line of the
//! build's log to a file of the job. It then adds the log and each output's closure to its blob
//! store and appends the `Finished` run.
//!
//! A job withdrawn while it runs is left, its run finished with the withdrawal. A job whose
//! `.drv` closure no provider serves, as when its submitter has gone, finishes failed with that
//! cause. The blobs of the newest [`KEPT`] jobs the builder finished stay tagged under
//! `control::RUNS` in its blob store, a function of the `run` fold, so a host installs a system's
//! closure and `locket build` fetches a log and outputs from the builder, one of the topology's
//! providers.
//!
//! The builder's directory holds the running job's files alone: its log and its outputs' links,
//! which root each output in nix's store until its closure is added.

mod error;

use std::convert::Infallible;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use client::Client;
use client::control::job::{self, Job, Jobs, Run, Runs, State, Target};
use client::control::{self, Closure, Declaration, Declarations};
use client::identity::{EndpointId, Report, file};
use client::log::{Batch, Record};
use client::net::Backoff;
use iroh_blobs::HashAndFormat;
use iroh_blobs::api::TempTag;
use nix::{Building, Daemon, Platform, StorePath};
use tokio::sync::watch;
use tracing::{info, warn};

pub use crate::error::{Error, Result};

/// How many of its newest finished jobs the builder keeps the blobs of.
pub const KEPT: usize = 16;

/// The longest the nix daemon takes to accept a connection or answer a query.
const DAEMON: Duration = Duration::from_mins(1);

/// The longest one derivation takes to build.
const BUILD: Duration = Duration::from_hours(6);

/// The first and longest wait before a transient failure is tried again.
const BACKOFF: (Duration, Duration) = (Duration::from_secs(1), Duration::from_mins(5));

/// The core's unit `builder`: its client, the directory of the running job's files, and the
/// socket of the nix daemon it builds through.
///
/// # Examples
///
/// ```no_run
/// use builder::Builder;
/// use client::Client;
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let client = Client::from_systemd()?.blobs("/var/lib/locket-builder/blobs").connect().await?;
/// Builder::new(client, "/var/lib/locket-builder/jobs").run().await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Builder {
    client: Client,
    dir: PathBuf,
    nix: PathBuf,
}

impl Builder {
    /// Returns the builder of `client`, keeping the running job's files in `dir`, building
    /// through the nix daemon at [`Daemon::SOCKET`].
    pub fn new(client: Client, dir: impl Into<PathBuf>) -> Builder {
        Builder {
            client,
            dir: dir.into(),
            nix: PathBuf::from(Daemon::SOCKET),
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

    /// Runs each job of the builder's platform, one at a time, until the newest `Declaration` no
    /// longer names the unit ([`Client::closed`]). A transient failure is tried again after a
    /// wait doubling from a second to five minutes.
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

    /// Runs each job the folds give the builder, and waits for the next, resetting `backoff`
    /// after each job it finishes.
    async fn jobs(&self, backoff: &mut Backoff) -> Result<Infallible> {
        let log = self.client.log();
        let mut declarations = log.fold(Declaration::newest).await.map_err(Error::Fold)?;
        let mut jobs = log.fold(Jobs::insert).await.map_err(Error::Fold)?;
        let mut runs = log.fold(Runs::insert).await.map_err(Error::Fold)?;
        loop {
            self.keep(&runs).await?;
            let platform = self.platform(&declarations);
            let next = match platform {
                Some(platform) => self.next(platform, &jobs, &runs).await?,
                None => None,
            };
            let Some((record, targets)) = next else {
                tokio::select! {
                    changed = declarations.changed() => changed.map_err(|_| Error::Ended)?,
                    changed = jobs.changed() => changed.map_err(|_| Error::Ended)?,
                    changed = runs.changed() => changed.map_err(|_| Error::Ended)?,
                }
                continue;
            };
            let job = record.offset;
            let (state, _held) = self.build(&record, &targets, &jobs).await?;
            let run = Run { job, state };
            let appended = log.writer().commit(Batch::new().put(&run)).await;
            let offset = appended
                .map_err(|source| Error::Append { job, source })?
                .start;
            info!(%job, %offset, "finished the job");
            clear(&self.dir).map_err(Error::Files)?;
            let finished =
                runs.wait_for(|runs| runs.get(job).is_some_and(|taken| taken.finished.is_some()));
            finished.await.map_err(|_| Error::Ended)?;
            backoff.reset();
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
    /// open job of `platform`, which it takes. `None` when there is neither, or another builder's
    /// take came first.
    async fn next(
        &self,
        platform: Platform,
        jobs: &watch::Receiver<Jobs>,
        runs: &watch::Receiver<Runs>,
    ) -> Result<Option<(Record<Job>, Vec<Target>)>> {
        let own = self.client.endpoint().id();
        let (taken, newest) = {
            let (jobs, runs) = (jobs.borrow(), runs.borrow());
            if let Some((record, targets)) = job::held(&jobs, &runs, own).into_iter().next() {
                return Ok(Some((record.clone(), targets.to_vec())));
            }
            let next = job::next(&jobs, &runs, platform);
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

    /// Builds each of `targets` of the job `record`, and returns its `Finished` state with the
    /// temporary tags holding the blobs it names. The job's withdrawal ends the build.
    async fn build(
        &self,
        record: &Record<Job>,
        targets: &[Target],
        jobs: &watch::Receiver<Jobs>,
    ) -> Result<(State, Vec<TempTag>)> {
        let job = record.offset;
        clear(&self.dir).map_err(Error::Files)?;
        let providers: Vec<EndpointId> = {
            let topology = self.client.topology();
            let providers = topology.borrow().providers();
            providers.into_iter().chain([record.author]).collect()
        };
        let mut daemon = self.daemon().await?;
        let path = self.dir.join(format!("{job}.log"));
        let file = fs_err::File::create(&path).map_err(Error::Files)?;
        let mut file = std::io::BufWriter::new(file);
        let mut built = Vec::new();
        let mut failure = None;
        for (index, target) in targets.iter().enumerate() {
            let out_link = self.dir.join(format!("{job}-{index}"));
            let lines = |building| {
                if let Building::Line(line) = building {
                    // A line the file fails to take is left out of the log, not the build.
                    let _ = writeln!(file, "{line}");
                }
            };
            let building = self.target(target, &providers, &mut daemon, &out_link, lines);
            let mut jobs = jobs.clone();
            let withdrawn = jobs.wait_for(|jobs| jobs.is_withdrawn(job));
            let built_one = tokio::select! {
                built = building => built?,
                _ = withdrawn => Err(String::from("withdrawn by its submitter")),
            };
            match built_one {
                Ok(output) => built.push(output),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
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

    /// Tags under `control::RUNS` the blobs of the newest [`KEPT`] jobs the builder finished,
    /// and no others.
    async fn keep(&self, runs: &watch::Receiver<Runs>) -> Result<()> {
        let own = self.client.endpoint().id();
        let kept: Vec<HashAndFormat> = {
            let runs = runs.borrow();
            let finished = runs.finished(own).rev().take(KEPT);
            let finished = finished.flat_map(|(log, closures)| {
                let closures = closures.iter().copied().map(closure::content);
                std::iter::once(HashAndFormat::raw(log)).chain(closures.collect::<Vec<_>>())
            });
            finished.collect()
        };
        let tagged = self.client.blobs().tag(&control::RUNS, kept).await;
        tagged.map_err(Error::Store)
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

/// Empties `dir`, which holds the files of the job running: its log and its outputs' links.
fn clear(dir: &Path) -> std::io::Result<()> {
    file::optional(fs_err::remove_dir_all(dir))?;
    fs_err::create_dir_all(dir)
}

#[cfg(test)]
mod tests;
