//! [`Jobs`]: a builder's build jobs, which `locket build` submits ([`protocol::job`]).
//!
//! The task folds the `job` and `run` topics. It runs again each job it took and has yet to
//! finish, then takes the oldest open job of its own platform, appending its `Taken` run
//! conditional on the `run` topic's newest record: of builders racing for a job one takes it, and
//! a conflict sends the others back to the folds. For each target it installs the `.drv` file's
//! closure from the store hosts and the submitter and builds it, as a builder builds a host's
//! system ([`Installer::build`]), writing each build log line to a file in `builder/jobs/`,
//! which holds the running job's files alone; then it adds the
//! outputs' closures and the log to its blob store and appends the `Finished` run. A job
//! withdrawn while it runs is left, its run finished with the withdrawal. A job whose `.drv` closure
//! no provider serves, as when its submitter has gone, finishes failed with that cause, which
//! names the submitter, the last provider tried. The blobs of the newest
//! [`KEPT`] jobs it finished stay tagged `job/` on its store, a function of the `run` fold, so the
//! submitter and anyone after it fetch the log and the outputs from the builder.

use std::convert::Infallible;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use identity::{EndpointId, Host, Id, Report};
use iroh_blobs::api::TempTag;
use iroh_blobs::{Hash, HashAndFormat};
use log::{Batch, Log, Offset, Record};
use nix::{Building, Daemon, Platform};
use object::{Prefix, Store};
use protocol::job::{self, Job, Jobs as JobFold, Run, Runs, State, Target};
use protocol::{Closure, Folds};
use tokio::sync::watch;
use tracing::{info, warn};

use super::backoff::{Backoff, Reconcile};
use super::transient;
use crate::install::Installer;

/// How many of its newest finished jobs a builder keeps the blobs of.
const KEPT: usize = 16;

/// The tags of the kept jobs' blobs.
const JOB: Prefix = Prefix::from_static("job");

/// A builder's jobs: its host, its directory, the blob store the outputs and logs enter,
/// the log, the folds of the `job` and `run` topics, and its installer.
#[derive(Debug)]
pub(crate) struct Jobs {
    host: EndpointId,
    dir: PathBuf,
    store: Store,
    log: Log,
    jobs: watch::Receiver<JobFold>,
    runs: watch::Receiver<Runs>,
    installer: Installer,
}

impl Jobs {
    /// Returns the jobs of the builder `host`, whose process reads `log`, keeping its logs and out-links
    /// below `state`, adding to `store` and installing with `installer`.
    ///
    /// # Errors
    ///
    /// Its directory failing to be created, and a fold failing.
    pub(crate) async fn new(
        host: Id<Host>,
        state: &Path,
        store: Store,
        log: &Log,
        installer: Installer,
    ) -> Result<Jobs> {
        let dir = state.join("builder").join("jobs");
        fs_err::create_dir_all(&dir)?;
        let jobs = log.fold::<Job, JobFold, _>(JobFold::insert).await?;
        let runs = log.fold::<Run, Runs, _>(Runs::insert).await?;
        Ok(Jobs {
            host: EndpointId::from(host),
            dir,
            store,
            log: log.clone(),
            jobs,
            runs,
            installer,
        })
    }

    /// Runs the jobs, waiting `backoff` after a failure ([`Backoff::run`]).
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(
        mut self,
        mut folds: Folds,
        mut backoff: Backoff,
    ) -> Result<Infallible> {
        backoff.run(&mut self, &mut folds).await
    }

    /// Returns the job to run next: one this builder took and has yet to finish, else the oldest
    /// open job of its platform, which it takes. `None` when there is neither, or another
    /// builder's take came first.
    ///
    /// # Errors
    ///
    /// The log failing to take the run.
    async fn next(&mut self) -> Result<Option<(Record<Job>, Vec<Target>)>> {
        let own = self.host;
        let (taken, newest) = {
            let (jobs, runs) = (self.jobs.borrow(), self.runs.borrow());
            if let Some((record, targets)) = job::held(&jobs, &runs, own).into_iter().next() {
                return Ok(Some((record.clone(), targets.to_vec())));
            }
            let next = job::next(&jobs, &runs, Platform::CURRENT);
            let next = next.map(|(record, targets)| (record.clone(), targets.to_vec()));
            (next, runs.newest())
        };
        let Some((record, targets)) = taken else {
            return Ok(None);
        };
        let run = Run {
            job: record.offset,
            state: State::Taken,
        };
        match self
            .log
            .writer()
            .commit(Batch::new().put_after(&run, newest))
            .await
        {
            Ok(_) => {
                info!(job = %record.offset, "took the job");
                Ok(Some((record, targets)))
            }
            Err(log::Error::Conflict { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Builds each of `targets` of the job `record` through `daemon` and returns the `Finished`
    /// state, the log's blob and the outputs' closures or why the build failed, with the
    /// temporary tags holding those blobs. The job's withdrawal ends the build, and a `.drv`
    /// closure no provider serves fails it.
    ///
    /// # Errors
    ///
    /// A failure that is [`transient`]: the run is tried again after the backoff.
    async fn build(
        &mut self,
        record: &Record<Job>,
        targets: &[Target],
        providers: &[EndpointId],
        daemon: &mut Daemon,
    ) -> Result<(State, Vec<TempTag>)> {
        let offset = record.offset;
        clear(&self.dir)?;
        let path = self.dir.join(format!("{offset}.log"));
        let mut file = std::io::BufWriter::new(fs_err::File::create(&path)?);
        let mut built = Vec::new();
        let mut failure = None;
        for (index, target) in targets.iter().enumerate() {
            let out_link = self.dir.join(format!("{offset}-{index}"));
            let lines = |building| {
                if let Building::Line(line) = building {
                    // A line the file fails to take is left out of the log, not the build.
                    let _ = writeln!(file, "{line}");
                }
            };
            let building = self.installer.build(
                &target.derivation,
                target.closure,
                providers,
                daemon,
                &out_link,
                lines,
            );
            let withdrawn = self.jobs.wait_for(|jobs| jobs.is_withdrawn(offset));
            let result = tokio::select! {
                result = building => match result {
                    Err(error) if unserved(&error) => Err(format!("{error:#}")),
                    result => result?,
                },
                _ = withdrawn => Err(String::from("withdrawn by its submitter")),
            };
            match result {
                Ok(output) => built.push(output),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        file.flush()?;
        drop(file);
        let held = self.store.add_path(&path).temp_tag().await?;
        let log = held.hash();
        let mut tags = vec![held];
        let result = match failure {
            Some(error) => Err(error),
            None => self.add(&built, daemon, &mut tags).await?,
        };
        Ok((State::Finished { log, result }, tags))
    }

    /// Adds the closure of each of `outputs` to the blob store, pushing onto `tags` the temporary
    /// tag holding each, and returns the closures, or why one failed to add.
    ///
    /// # Errors
    ///
    /// A failure to add that is [`transient`].
    async fn add(
        &self,
        outputs: &[nix::StorePath],
        daemon: &mut Daemon,
        tags: &mut Vec<TempTag>,
    ) -> Result<Result<Vec<Closure>, String>> {
        let mut closures = Vec::new();
        for output in outputs {
            match closure::add(&self.store, output, daemon).await {
                Ok((closure, held)) => {
                    closures.push(closure);
                    tags.push(held);
                }
                Err(error) if error.is_transient() => return Err(error.into()),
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

    /// Tags `job/` the blobs of the newest [`KEPT`] jobs this builder finished, and no others.
    ///
    /// # Errors
    ///
    /// The store failing.
    async fn keep(&self) -> Result<()> {
        let own = self.host;
        let kept: Vec<HashAndFormat> = {
            let runs = self.runs.borrow();
            let finished = runs.finished(own).rev().take(KEPT);
            finished
                .flat_map(|(log, closures)| {
                    let log = HashAndFormat::raw(log);
                    let closures = closures.to_vec();
                    let closures = closures.into_iter().map(closure::content);
                    std::iter::once(log).chain(closures)
                })
                .collect()
        };
        self.store.tag(&JOB, kept).await?;
        Ok(())
    }
}

/// Returns whether `error` is a closure no provider served ([`closure::Error::Unserved`]).
fn unserved(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<closure::Error>(),
            Some(closure::Error::Unserved { .. })
        )
    })
}

/// Empties `dir`, which holds the files of the job running: its log and its outputs' links.
///
/// # Errors
///
/// The directory failing to be removed or created.
fn clear(dir: &Path) -> std::io::Result<()> {
    match fs_err::remove_dir_all(dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs_err::create_dir_all(dir)
}

impl Reconcile for Jobs {
    const TASK: &'static str = "jobs";

    /// Runs each job the folds give this builder, one at a time, and waits for the next.
    async fn reconcile(&mut self, folds: &mut Folds) -> Result<()> {
        loop {
            self.keep().await?;
            let Some((record, targets)) = self.next().await? else {
                tokio::select! {
                    changed = self.jobs.changed() => changed.context("the job fold ended")?,
                    changed = self.runs.changed() => changed.context("the run fold ended")?,
                }
                continue;
            };
            let providers: Vec<EndpointId> = {
                let folds = folds.borrow();
                let declaration = folds.declaration();
                let stores =
                    declaration.map(|declaration| declaration.payload.topology().providers());
                let stores = stores.into_iter().flatten().map(EndpointId::from);
                stores.chain([record.author]).collect()
            };
            let mut daemon = self.installer.daemon().await?;
            let (state, _held) = match self.build(&record, &targets, &providers, &mut daemon).await
            {
                Ok(built) => built,
                Err(error) if transient(&error) => {
                    return Err(error.context(format!("failed to run job `{}`", record.offset)));
                }
                Err(error) => {
                    warn!(job = %record.offset, error = %format_args!("{error:#}"), "failed to run the job");
                    let state = State::Finished {
                        log: Hash::EMPTY,
                        result: Err(format!("{error:#}")),
                    };
                    (state, Vec::new())
                }
            };
            let run = Run {
                job: record.offset,
                state,
            };
            let offset: Offset = self
                .log
                .writer()
                .commit(Batch::new().put(&run))
                .await?
                .start;
            info!(job = %record.offset, %offset, "finished the job");
            clear(&self.dir)?;
            self.runs
                .wait_for(|runs| {
                    runs.get(record.offset)
                        .is_some_and(|taken| taken.finished.is_some())
                })
                .await
                .context("the run fold ended")?;
            self.keep().await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use identity::SecretKey;
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{Endpoint, RelayMode};
    use log::server::Server;
    use nix::StorePath;
    use protocol::{Deploys, Statuses};

    use super::*;

    /// The longest the test waits for the builder.
    const WAIT: Duration = Duration::from_secs(20);

    /// Binds an endpoint under the key of `seed` on loopback alone, finding others through
    /// `lookup`.
    async fn endpoint(seed: u8, lookup: &MemoryLookup) -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[seed; 32]))
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .expect("a loopback address")
            .address_lookup(lookup.clone())
            .bind()
            .await
            .expect("an endpoint")
    }

    // A builder that starts holding a job whose submitter is gone finishes it failed, as no
    // provider serves its `.drv` closure, and then takes and builds the next job.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_held_job_whose_submitter_is_gone_fails_and_the_next_is_built() {
        let state = tempfile::tempdir().expect("a directory");
        let server =
            Server::open(state.path().join("log"), |_: &EndpointId, _: &str| true).expect("a log");
        let lookup = MemoryLookup::new();
        let builder = endpoint(1, &lookup).await;
        let gone = endpoint(2, &lookup).await;
        let submitter = endpoint(3, &lookup).await;
        lookup.add_endpoint_info(builder.addr());
        lookup.add_endpoint_info(submitter.addr());

        let submitted = nix::test_utils::Store::serve(&state.path().join("submitted.socket"));
        let mut daemon = Daemon::connect(submitted.socket())
            .await
            .expect("the daemon");
        let mut targets = Vec::new();
        let mut stores = Vec::new();
        for (endpoint, name) in [(&gone, "gone"), (&submitter, "next")] {
            let derivation = submitted.derivation::<StorePath>(name, Ok(name.to_owned()));
            let store = Store::memory(endpoint);
            let (closure, held) = closure::add(&store, derivation.drv_path(), &mut daemon)
                .await
                .expect("the closure");
            targets.push(Target {
                derivation,
                closure,
            });
            stores.push((store, held));
        }
        let _router = Router::builder(submitter.clone())
            .accept(object::ALPN, stores[1].0.clone())
            .spawn();
        let mut offsets = Vec::new();
        for (endpoint, target) in [&gone, &submitter].into_iter().zip(&targets) {
            let job = Job::Submitted {
                platform: Platform::CURRENT,
                targets: vec![target.clone()],
            };
            let writer = server.client(endpoint).writer();
            let committed = writer.commit(Batch::new().put(&job)).await;
            offsets.push(committed.expect("the job").start);
        }
        let (held, next) = (offsets[0], offsets[1]);
        let log = server.client(&builder);
        let taken = Run {
            job: held,
            state: State::Taken,
        };
        let writer = log.writer();
        let committed = writer.commit(Batch::new().put(&taken)).await;
        committed.expect("the take");

        let built = nix::test_utils::Store::serve(&state.path().join("built.socket"));
        let store = Store::memory(&builder);
        let installer = Installer::new(builder.clone(), Some(store.clone()), built.socket());
        let host = builder.id().to_string().parse().expect("an id");
        let jobs = Jobs::new(host, state.path(), store, &log, installer)
            .await
            .expect("the jobs");
        let (_declared, declarations) = watch::channel(None);
        let (_reported, statuses) = watch::channel(Statuses::default());
        let deploys = log.fold(Deploys::insert).await.expect("the fold");
        let folds = Folds::new(declarations, deploys, statuses);
        let running = tokio::spawn(jobs.run(folds, Backoff::new(Duration::from_millis(10))));

        let mut runs = log
            .fold::<Run, Runs, _>(Runs::insert)
            .await
            .expect("the fold");
        let finished = |runs: &Runs, job: Offset| {
            let taken = runs.get(job)?;
            taken.finished.as_ref().map(|run| run.payload.state.clone())
        };
        let waited = runs.wait_for(|runs| finished(runs, next).is_some());
        tokio::time::timeout(WAIT, waited)
            .await
            .expect("the next job finished")
            .expect("the fold");
        let runs = runs.borrow();
        assert!(
            matches!(
                finished(&runs, held),
                Some(State::Finished { result: Err(_), .. })
            ),
            "{:?}",
            finished(&runs, held)
        );
        assert!(
            matches!(
                finished(&runs, next),
                Some(State::Finished { result: Ok(_), .. })
            ),
            "{:?}",
            finished(&runs, next)
        );
        assert_eq!(built.built(), [targets[1].derivation.out_path().clone()]);
        running.abort();
    }
}
