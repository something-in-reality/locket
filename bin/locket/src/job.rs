//! `locket build OUTPUT...` and `locket build image [LOCKET/]HOST`: derivations built as a job
//! on the log ([`protocol::job`]) by a builder of their platform, or by this machine's nix when
//! the locket runs none.
//!
//! The command evaluates each target to its derivation, which `nix` writes to this machine's
//! store, and finds the builders of the derivations' platform: the builders the locket's file
//! declares on that platform, of those the log's newest `Declaration` names, or, run where only a
//! membership names the locket, the `Declaration`'s builders. With none, or when the log does not
//! answer, it builds through the local nix daemon, printing each build log line as it arrives,
//! and says so in one line. With one, it submits the job and serves the closure of each `.drv`
//! file from its own endpoint until the job ends; a builder takes it and appends the outcome. The
//! command then prints the build log the builder holds as a blob, and fetches each output's
//! closure from the builder into the local store. The outputs are not rooted, as `nix build --no-link` leaves them.
//!
//! SIGINT, SIGTERM or SIGHUP withdraws the job, which a builder running it leaves. A job no builder takes
//! within [`TAKE`], while no builder of its platform runs another, is withdrawn and refused: a
//! builder of a release before `locket build` folds no `job` topic.

use std::fs::DirBuilder;
use std::io::{self, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use declaration::{Locket, Machine};
use identity::{EndpointId, Name, Root, Seed};
use iroh::protocol::Router;
use iroh_blobs::{Hash, HashAndFormat};
use log::{Batch, Log, Offset, Record};
use nix::{Building, Daemon, Derivation, Output as _, Platform, StorePath};
use object::Store;
use protocol::job::{self, Job, Jobs, Run, Runs, State, Target};
use protocol::{Declaration, Topology};
use tokio::signal::unix::{SignalKind, signal};

use crate::settings::{self, HostRef, Settings, Source};
use deploy::create::Disks;
use deploy::reach::{self, Reach};
use deploy::shell::Help;

/// How long a submitted job waits for a builder to take it while no builder of its platform runs
/// another job.
const TAKE: Duration = Duration::from_mins(1);

/// The exit code of a build a signal ended.
const INTERRUPTED: u8 = 130;

/// What `locket build` builds.
#[derive(Debug)]
pub(crate) enum Wanted {
    /// Flake outputs, as `nix build` names them.
    Outputs(Vec<String>),
    /// The image a new machine for a host boots.
    Image(HostRef),
}

/// How a build ended without failing.
#[derive(Debug, PartialEq, Eq)]
enum Realised {
    /// The outputs are in the local store.
    Built,
    /// A signal ended the command, withdrawing the job if it had yet to finish.
    Interrupted,
}

/// Builds `wanted`, prints each output's store path, or the image's written path, and returns
/// the exit code: 0 built, 130 ended by a signal ([`interrupted`]).
///
/// # Errors
///
/// A target failing to evaluate, outputs of more than one platform, the log refusing the job or
/// failing to answer, no builder taking the job, the build failing, and its outputs failing to
/// reach the local store.
pub(crate) async fn run(settings: &Settings, wanted: Wanted) -> Result<ExitCode> {
    let root = settings::root()?;
    let mut daemon = Daemon::connect(Daemon::SOCKET)
        .await
        .context("failed to connect to the nix daemon")?;
    match wanted {
        Wanted::Outputs(outputs) => {
            let source = settings.source(None)?;
            let (platform, derivations) = evaluate(&outputs).await?;
            let declaration = match &source {
                Source::Files { file, .. } => Some(settings::open(file, &root)?),
                Source::Membership(_) => None,
            };
            let place = Place {
                root: &root,
                source: &source,
                declaration: declaration.as_ref(),
                platform,
                except: None,
            };
            if realise(&place, &derivations, &mut daemon).await? == Realised::Interrupted {
                return Ok(ExitCode::from(INTERRUPTED));
            }
            for derivation in &derivations {
                println!("{}", derivation.out_path());
            }
            Ok(ExitCode::SUCCESS)
        }
        Wanted::Image(host) => image(settings, &root, &host, &mut daemon).await,
    }
}

/// Evaluates each of `outputs` and returns their platform and derivations, in order.
///
/// # Errors
///
/// An output failing to evaluate, and outputs of more than one platform.
async fn evaluate(outputs: &[String]) -> Result<(Platform, Vec<Derivation<StorePath>>)> {
    let mut evaluated: Vec<(Derivation<StorePath>, Platform)> = Vec::new();
    for output in outputs {
        let derivation = nix::installable::<StorePath>(output)
            .await
            .with_context(|| format!("failed to evaluate `{output}`"))?;
        evaluated.push(derivation);
    }
    let platform = evaluated.first().map(|(_, platform)| *platform);
    let platform = platform.context("no output to build")?;
    if let Some(((_, other), output)) =
        (evaluated.iter().zip(outputs)).find(|((_, of), _)| *of != platform)
    {
        bail!(Help::new(
            format!(
                "`{output}` builds on {other} and `{}` on {platform}",
                outputs[0]
            ),
            "build one platform's outputs at a time"
        ));
    }
    Ok((
        platform,
        evaluated
            .into_iter()
            .map(|(derivation, _)| derivation)
            .collect(),
    ))
}

/// Builds the image a new machine for `host` boots and writes it with the host's credential to
/// `<locket>/<host>.raw` below locket's cache directory, in place of the one written before, and
/// prints its path. The image holds the host's seed, so it and its directories are the user's
/// alone. Refuses a Mac, a guest and a cloud host, each naming the run that creates it. Returns
/// the exit code, as [`run`] does.
async fn image(
    settings: &Settings,
    root: &Seed<Root>,
    host: &HostRef,
    daemon: &mut Daemon,
) -> Result<ExitCode> {
    let top = settings.top()?;
    let (locket, file) = settings.locket_of(&top, host)?;
    let declaration = settings::open(&file, root)?;
    let name = &host.host;
    let declared = declaration.host(name)?;
    match declared.machine() {
        Machine::Own(platform) if platform.is_darwin() => {
            bail!(Help::new(
                format!("failed to build disk of Mac `{name}`"),
                "run `locket deploy` on it"
            ))
        }
        Machine::Own(_) => {}
        Machine::Guest(guest) => bail!(Help::new(
            format!("failed to build disk of guest `{name}`"),
            format!(
                "run `locket deploy` on its hypervisor `{}`",
                guest.hypervisor()
            )
        )),
        Machine::Cloud(_) => bail!(Help::new(
            format!("failed to build disk of cloud host `{name}`"),
            "run `locket deploy`"
        )),
    }
    let flake = build::Flake::new(daemon, &declaration, &top)
        .await
        .context("failed to lock the locket's flake")?;
    let disks = Disks::new(&flake, root);
    let derivation = disks.image(declared).await?;
    let source = Source::Files {
        top: top.clone(),
        name: locket.clone(),
        file,
    };
    let place = Place {
        root,
        source: &source,
        declaration: Some(&declaration),
        platform: declared.platform(),
        except: Some(name),
    };
    let built = [derivation.clone().cast()];
    if realise(&place, &built, daemon).await? == Realised::Interrupted {
        return Ok(ExitCode::from(INTERRUPTED));
    }
    let image = build::Image::from_derivation(&derivation)
        .with_context(|| format!("failed to read the image `{}`", derivation.out_path()))?;
    let directory = settings::cache()?.join(locket.as_str());
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .with_context(|| format!("failed to create `{}`", directory.display()))?;
    let path = directory.join(format!("{name}.raw"));
    // An image not written before is nothing to replace.
    if let Err(error) = fs_err::remove_file(&path)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    let built = disks.stamp(declared, image, &path).await?;
    let kind = if build::boots_own_image(&declaration, declared) {
        format!("image of host `{name}`")
    } else {
        format!("base {} image", declared.platform())
    };
    eprintln!("wrote {kind}, {built}, with host `{name}`'s credential");
    println!("{}", path.display());
    Ok(ExitCode::SUCCESS)
}

/// Where a build's builders are found: the key, the locket's source and, when its files are at
/// hand, its declaration; the derivations' platform; and a host that builds none of them, the
/// host whose image they are.
struct Place<'a> {
    root: &'a Seed<Root>,
    source: &'a Source,
    declaration: Option<&'a Locket>,
    platform: Platform,
    except: Option<&'a Name>,
}

impl Place<'_> {
    /// Returns the builders of the platform among the builders of `running`, the topology of
    /// the log's newest `Declaration`: those the locket's file declares on the platform, but the
    /// excepted host; without the file, each of `running`'s.
    fn builders(&self, running: &Topology) -> Vec<Name> {
        let running = running.roles().builder().iter();
        let builders = running.filter(|name| Some(*name) != self.except);
        let builders = builders.filter(|name| {
            self.declaration.is_none_or(|declaration| {
                (declaration.host(name)).is_ok_and(|host| host.platform() == self.platform)
            })
        });
        builders.cloned().collect()
    }
}

/// Builds `derivations` on a builder of `place`'s platform, or here when the locket runs none,
/// and leaves their outputs in `daemon`'s store.
///
/// # Errors
///
/// The errors of [`run`] but evaluation's.
async fn realise(
    place: &Place<'_>,
    derivations: &[Derivation<StorePath>],
    daemon: &mut Daemon,
) -> Result<Realised> {
    let platform = place.platform;
    let membership = place.source.membership(place.root)?;
    let locket = membership.name();
    let probe = place.source.reach(place.root).await?;
    let (log, _) = probe.log();
    let newest = probe.close_after(newest(&log)).await;
    let newest = match newest {
        Ok(newest) => newest,
        // A locket whose log does not answer is one whose first host is yet to boot, the
        // reason this machine builds its image, when the locket's file is at hand.
        Err(error) if error.is_timeout() && place.declaration.is_some() => {
            eprintln!("the log of locket `{locket}` does not answer; building on this machine");
            return locally(derivations, daemon).await;
        }
        Err(error) => {
            return Err(anyhow::Error::from(error))
                .with_context(|| format!("failed to read the log of locket `{locket}`"));
        }
    };
    let topology = newest.as_ref().map(Declaration::topology);
    let builders = topology.map(|topology| place.builders(topology));
    let Some(topology) = topology.filter(|_| builders.is_some_and(|names| !names.is_empty()))
    else {
        eprintln!("no builder for {platform} runs in locket `{locket}`; building on this machine");
        return locally(derivations, daemon).await;
    };
    let hosts = topology.hosts().values().copied();
    let reach = Reach::new(&membership, place.root, hosts, reach::endpoint(&membership)).await?;
    reach
        .close_after(remotely(&reach, topology, platform, derivations, daemon))
        .await
}

/// Returns the payload of the newest `Declaration` `log` holds.
///
/// # Errors
///
/// The log refusing the fold or not answering within its timeout.
async fn newest(log: &Log) -> log::Result<Option<Declaration>> {
    let newest = |newest: &mut Option<Declaration>, record: Record<Declaration>| {
        *newest = Some(record.payload);
    };
    let folded = log.fold(newest).await?;
    let newest = folded.borrow().clone();
    Ok(newest)
}

/// Builds `derivations` through `daemon`, printing each build log line to standard error as it
/// arrives, each output rooted until the build ends.
///
/// # Errors
///
/// A build failing.
async fn locally(derivations: &[Derivation<StorePath>], daemon: &mut Daemon) -> Result<Realised> {
    let links = tempfile::tempdir()?;
    for (index, derivation) in derivations.iter().enumerate() {
        let print = |building| {
            if let Building::Line(line) = building {
                eprintln!("{line}");
            }
        };
        let link = links.path().join(index.to_string());
        derivation
            .build(daemon, &link, print)
            .await
            .with_context(|| format!("failed to build `{}`", derivation.drv_path()))?;
    }
    Ok(Realised::Built)
}

/// What the submitter waits for in a job's run.
enum Waited<T> {
    /// What it waited for.
    Came(T),
    /// [`TAKE`] passed with no builder taking the job and none of its platform running another.
    Untaken,
    /// A signal ([`interrupted`]).
    Interrupted,
}

/// Submits `derivations` as a job of `platform` through `reach`, whose topology is `topology`,
/// serving their `.drv` files' closures until the job ends; prints the build log; and installs
/// the outputs' closures from the builder into `daemon`'s store.
///
/// # Errors
///
/// The errors of [`run`] but evaluation's.
async fn remotely(
    reach: &Reach,
    topology: &Topology,
    platform: Platform,
    derivations: &[Derivation<StorePath>],
    daemon: &mut Daemon,
) -> Result<Realised> {
    let (log, _) = reach.log();
    let store = Store::memory(reach.endpoint());
    let _router = Router::builder(reach.endpoint().clone())
        .accept(object::ALPN, store.clone())
        .spawn();
    let mut held = Vec::new();
    let mut targets = Vec::new();
    for derivation in derivations {
        let (closure, tag) = closure::add(&store, derivation.drv_path(), daemon)
            .await
            .with_context(|| format!("failed to add `{}` to the store", derivation.drv_path()))?;
        held.push(tag);
        targets.push(Target {
            derivation: derivation.clone(),
            closure,
        });
    }
    let folds = tokio::try_join!(
        log.fold::<Job, Jobs, _>(Jobs::insert),
        log.fold::<Run, Runs, _>(Runs::insert),
    );
    let (jobs, mut runs) = folds.context("failed to read the log")?;
    let interrupted = interrupted()?;
    tokio::pin!(interrupted);
    let submitted = Job::Submitted { platform, targets };
    let committed = log.writer().commit(Batch::new().put(&submitted)).await;
    let job = committed.context("failed to submit the build")?.start;

    let builder = loop {
        let taken = tokio::time::timeout(TAKE, runs.wait_for(|runs| runs.get(job).is_some()));
        let waited = tokio::select! {
            taken = taken => match taken {
                Ok(taken) => Waited::Came(taken.context("the log stream ended")?.get(job).map(|taken| taken.builder)),
                Err(_) => Waited::Untaken,
            },
            _ = &mut interrupted => Waited::Interrupted,
        };
        match waited {
            Waited::Came(builder) => break builder.expect("the run of a taken job"),
            Waited::Untaken if job::running(&jobs.borrow(), &runs.borrow(), platform) => {}
            Waited::Untaken => {
                withdraw(&log, job).await?;
                return Err(Help::new(
                    format!("no builder for {platform} has taken the build"),
                    "a builder takes builds once it runs a release of locket with `locket build`, \
                     which `locket deploy` installs",
                )
                .into());
            }
            Waited::Interrupted => {
                withdraw(&log, job).await?;
                return Ok(Realised::Interrupted);
            }
        }
    };
    let name = (topology.hosts().iter())
        .find(|(_, id)| EndpointId::from(**id) == builder)
        .map_or_else(|| builder.to_string(), |(name, _)| name.to_string());
    eprintln!("building on `{name}`");

    let finished =
        runs.wait_for(|runs| (runs.get(job)).is_some_and(|taken| taken.finished.is_some()));
    let finished = tokio::select! {
        finished = finished => {
            let runs = finished.context("the log stream ended")?;
            let run = runs.get(job).and_then(|taken| taken.finished.clone());
            run.expect("the finished run of a finished job").payload.state
        }
        _ = &mut interrupted => {
            withdraw(&log, job).await?;
            return Ok(Realised::Interrupted);
        }
    };
    let State::Finished {
        log: build_log,
        result,
    } = finished
    else {
        unreachable!("a finished run is `Finished`");
    };
    let fetched = async {
        if build_log != Hash::EMPTY {
            store
                .fetch(HashAndFormat::raw(build_log), [builder])
                .await
                .with_context(|| format!("failed to fetch the build log from `{name}`"))?;
            let bytes = store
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
        drop(held);
        anyhow::Ok(Realised::Built)
    };
    tokio::select! {
        realised = fetched => realised,
        () = &mut interrupted => Ok(Realised::Interrupted),
    }
}

/// Returns what completes at the first SIGINT, SIGTERM or SIGHUP the process takes from this call
/// on: an interrupt, `kill` or `timeout`, and a closed terminal.
///
/// # Errors
///
/// A signal failing to be listened for.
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
///
/// # Errors
///
/// The log failing to take the withdrawal.
async fn withdraw(log: &Log, job: Offset) -> Result<()> {
    let withdrawn = Job::Withdrawn { job };
    log.writer()
        .commit(Batch::new().put(&withdrawn))
        .await
        .context("failed to withdraw the build")?;
    Ok(())
}
