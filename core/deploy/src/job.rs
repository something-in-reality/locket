//! [`outputs`] and [`image`]: `locket build OUTPUT...` and `locket build image HOST`.
//!
//! A build of outputs is a job ([`control::job`]): the command evaluates each output to its
//! derivation, submits them as one `Job` of their platform under the log's newest
//! `Declaration`, and serves the closure of each `.drv` file from its endpoint; a builder of the
//! platform takes it and appends its `Run`. The command then prints the build log the builder
//! holds as a blob, fetches each output's closure from the builder into nix's store, and prints
//! each output's store path. A platform no builder has is refused ([`control::job::Job::submit`]).
//!
//! SIGINT, SIGTERM or SIGHUP withdraws the job, which a builder running it leaves. A job no
//! builder takes within [`TAKE`], while no builder of its platform runs another, is withdrawn and
//! refused.
//!
//! An image is built on this machine, as `deploy` builds the images of the machines it creates,
//! and written with the host's credential.

use std::fs::DirBuilder;
use std::io::{self, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use control::job::{self, Job, Jobs, Runs, State, Target};
use control::{Declaration, Folds};
use identity::{EndpointId, Name};
use iroh_blobs::{Hash, HashAndFormat};
use log::{Batch, Log, Offset};
use nix::{Daemon, Derivation, Platform, StorePath};
use tokio::signal::unix::{SignalKind, signal};

use crate::evaluate::{self, EXISTING};
use crate::reach::Reach;
use crate::render::Help;
use crate::{Deploy, Exit, machines};

/// How long a submitted job waits for a builder to take it while no builder of its platform runs
/// another job.
pub const TAKE: Duration = Duration::from_secs(60);

/// Builds the flake outputs `outputs` as a job on the locket `reach` reaches, through nix's
/// `daemon`, and prints each output's store path. Returns [`Exit::Converged`] once built, and
/// [`Exit::Interrupted`] when a signal withdrew the job.
///
/// # Errors
///
/// An output failing to evaluate, outputs of more than one platform, no `Declaration` or no
/// builder of the platform ([`control::Error::NoBuilder`]), the log refusing the job, no builder
/// taking it, the build failing, and its outputs failing to reach nix's store.
pub async fn outputs(reach: &Reach, outputs: &[String], daemon: &mut Daemon) -> Result<Exit> {
    let (platform, derivations) = evaluate_outputs(outputs).await?;
    let folds = Folds::fold(reach.log())
        .await
        .context("failed to fold the log")?;
    let newest = folds
        .borrow()
        .declaration()
        .map(|newest| newest.payload.clone());
    let newest = newest
        .ok_or_else(|| Help::new("no declaration in the log", "run `locket deploy` first"))?;
    let mut targets = Vec::new();
    let mut held = Vec::new();
    for derivation in &derivations {
        let added = closure::add(reach.blobs(), derivation.drv_path(), daemon).await;
        let (closure, tag) =
            added.with_context(|| format!("failed to add `{}`", derivation.drv_path()))?;
        held.push(tag);
        targets.push(Target {
            derivation: derivation.clone(),
            closure,
        });
    }
    let submitted = Job::submit(&newest, platform, targets)?;
    reach.declare(&newest);
    let realised = remotely(reach, &newest, submitted, &derivations, daemon).await?;
    drop(held);
    if realised == Exit::Converged {
        for derivation in &derivations {
            println!("{}", derivation.out_path());
        }
    }
    Ok(realised)
}

/// Evaluates each of `outputs` and returns their platform and derivations, in order.
async fn evaluate_outputs(outputs: &[String]) -> Result<(Platform, Vec<Derivation<StorePath>>)> {
    let mut derivations = Vec::new();
    let mut platform = None;
    for output in outputs {
        let evaluated = nix::installable::<StorePath>(output).await;
        let (derivation, of) =
            evaluated.with_context(|| format!("failed to evaluate `{output}`"))?;
        let first = *platform.get_or_insert(of);
        if of != first {
            bail!(Help::new(
                format!("`{output}` builds on {of} and `{}` on {first}", outputs[0]),
                "build one platform's outputs at a time"
            ));
        }
        derivations.push(derivation);
    }
    Ok((platform.context("no output to build")?, derivations))
}

/// Submits `submitted` through `reach`, whose newest `Declaration` is `newest`, serving the
/// `.drv` files' closures until the job ends; prints the build log; and installs the outputs'
/// closures of `derivations` from the builder into `daemon`'s store.
async fn remotely(
    reach: &Reach,
    newest: &Declaration,
    submitted: Job,
    derivations: &[Derivation<StorePath>],
    daemon: &mut Daemon,
) -> Result<Exit> {
    let Job::Submitted { platform, .. } = submitted else {
        unreachable!("`Job::submit` returns a submitted job");
    };
    let log = reach.log();
    let folds = tokio::try_join!(log.fold(Jobs::insert), log.fold(Runs::insert));
    let (jobs, mut runs) = folds.context("failed to read the log")?;
    let interrupted = interrupted()?;
    tokio::pin!(interrupted);
    let committed = log.writer().commit(Batch::new().put(&submitted)).await;
    let job = committed.context("failed to submit the build")?.start;

    let builder = loop {
        let taken = async {
            let taken = runs.wait_for(|runs| runs.get(job).is_some()).await;
            taken.map(|runs| runs.get(job).map(|taken| taken.builder))
        };
        tokio::select! {
            taken = taken => {
                let taken = taken.context("the log stream ended")?;
                break taken.expect("the run of a taken job");
            }
            () = tokio::time::sleep(TAKE) => {
                if job::running(&jobs.borrow(), &runs.borrow(), platform) {
                    continue;
                }
                withdraw(log, job).await?;
                bail!(Help::new(
                    format!("no builder for {platform} has taken the build"),
                    "a builder takes builds while its host runs; run `locket status` to see it",
                ));
            }
            () = &mut interrupted => {
                withdraw(log, job).await?;
                return Ok(Exit::Interrupted);
            }
        }
    };
    let topology = newest.topology();
    let name = (topology.units().iter())
        .find(|unit| EndpointId::from(unit.id) == builder)
        .and_then(|unit| topology.name(unit.host))
        .map_or_else(|| builder.to_string(), Name::to_string);
    eprintln!("building on `{name}`");

    let finished = runs.wait_for(|runs| (runs.get(job)).is_some_and(|run| run.finished.is_some()));
    let state = tokio::select! {
        finished = finished => {
            let runs = finished.context("the log stream ended")?;
            let run = runs.get(job).and_then(|taken| taken.finished.clone());
            run.expect("the finished run of a finished job").payload.state
        }
        () = &mut interrupted => {
            withdraw(log, job).await?;
            return Ok(Exit::Interrupted);
        }
    };
    let State::Finished {
        log: build_log,
        result,
    } = state
    else {
        unreachable!("a finished run is `Finished`");
    };
    let fetched = async {
        if build_log != Hash::EMPTY {
            let blobs = reach.blobs();
            blobs
                .fetch(HashAndFormat::raw(build_log), [builder])
                .await
                .with_context(|| format!("failed to fetch the build log from `{name}`"))?;
            let bytes = blobs
                .get_bytes(build_log)
                .await
                .context("failed to read the build log")?;
            io::stderr()
                .write_all(&bytes)
                .context("failed to print the build log")?;
        }
        let closures = result
            .map_err(|error| anyhow!(error))
            .with_context(|| format!("failed to build on `{name}`"))?;
        for (derivation, closure) in derivations.iter().zip(closures) {
            if derivation.built(daemon).await? {
                continue;
            }
            let progress = |_, _| {};
            closure::install(closure, None, reach.endpoint(), [builder], daemon, progress)
                .await
                .with_context(|| {
                    format!("failed to fetch `{}` from `{name}`", derivation.out_path())
                })?;
        }
        anyhow::Ok(Exit::Converged)
    };
    tokio::select! {
        fetched = fetched => fetched,
        () = interrupted => Ok(Exit::Interrupted),
    }
}

/// Returns what completes at the first SIGINT, SIGTERM or SIGHUP the process takes from this call
/// on: an interrupt, `kill` or `timeout`, and a closed terminal.
fn interrupted() -> Result<impl Future<Output = ()>> {
    let mut interrupt = signal(SignalKind::interrupt()).context("failed to handle SIGINT")?;
    let mut terminate = signal(SignalKind::terminate()).context("failed to handle SIGTERM")?;
    let mut hangup = signal(SignalKind::hangup()).context("failed to handle SIGHUP")?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
        }
    })
}

/// Withdraws the job at `job`.
async fn withdraw(log: &Log, job: Offset) -> Result<()> {
    let withdrawn = Job::Withdrawn { job };
    log.writer()
        .commit(Batch::new().put(&withdrawn))
        .await
        .context("failed to withdraw the build")?;
    Ok(())
}

/// Builds the image a new machine of host `name` boots, as `deploy` builds it for a machine it
/// creates, and writes it with the host's credential to `<name>.raw` in `directory`, in place of
/// the one written before; prints its path. The image holds the host's seed, so it and
/// `directory` are the user's alone. Refuses a Mac and a host whose driver makes its machine,
/// each naming the run that makes it.
///
/// # Errors
///
/// A host the locket does not declare, evaluation failing, and the image failing to build or to
/// write.
pub async fn image(deploy: &Deploy<'_>, name: &Name, directory: &Path) -> Result<Exit> {
    let host = deploy.locket.host(name)?;
    let kind = host
        .machine()
        .map_or(EXISTING, |machine| machine.kind.as_str());
    if host.system().is_darwin() {
        bail!(Help::new(
            format!("failed to build disk of Mac `{name}`"),
            "a Mac boots no image: install nix-darwin on it, then run `locket deploy`"
        ));
    }
    if kind != EXISTING {
        bail!(Help::new(
            format!("failed to build disk of host `{name}`, whose machine `{kind}` makes"),
            "run `locket deploy`"
        ));
    }
    let declared = evaluate::evaluate(deploy.locket, deploy.root, deploy.evaluate).await?;
    let mut daemon = Daemon::connect(&deploy.nix)
        .await
        .context("failed to connect to nix's daemon")?;
    let hosts = [name.clone()];
    let images = machines::images(
        &declared,
        deploy.evaluate,
        deploy.locket,
        &hosts,
        &mut daemon,
    )
    .await?;
    let image = images.get(name).expect("the image of the host built");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| format!("failed to create `{}`", directory.display()))?;
    let path = directory.join(format!("{name}.raw"));
    // An image not written before is nothing to replace.
    if let Err(error) = fs_err::remove_file(&path)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    let credential = deploy.locket.credential(deploy.root, host)?;
    let (image, written) = (image.clone(), path.clone());
    let stamped = tokio::task::spawn_blocking(move || image.stamp(&credential, written)).await?;
    stamped.with_context(|| format!("failed to write `{}`", path.display()))?;
    eprintln!("wrote the image of host `{name}` with its credential");
    println!("{}", path.display());
    Ok(Exit::Converged)
}
