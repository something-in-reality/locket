//! [`Systemd`]: a NixOS host's [`Platform`] under systemd.
//!
//! The process reports what the host's boot and its last switch left ([`observed`]), from the
//! links to the system the host runs, the system it booted and the system its profile names
//! ([`Paths`]), the trial the state directory records, and whether a switch runs. It appends each
//! failure the log is missing, removes the trial it settled, waits for a switch under way and
//! observes again, and appends the `Status` of the system the host runs once that system is
//! committed. Its switch starts `locket-daemon switch` as a transient unit ([`Launcher`]), which
//! records its trial, and waits for it to end.
//!
//! The reconcile that reaches its switch confirms a trial. While a switch runs whose unconfirmed
//! trial is of the system the host runs, the report returns at once, the system uncommitted, and
//! the reconcile goes on through the log's folds and the nix daemon to [`Platform::switch`].
//! There the process starts a transient unit as a switch starts ([`Launcher::version`]), over
//! the connection to systemd's manager it has used at least once before, and records the trial
//! as confirmed once a new fold of the log resolves. A process that fails on the way records why
//! beside the trial, and the switch, unconfirmed within its bound, fails with that cause and goes
//! back.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use control::{Folds, Status};
use identity::{Credential, Format as _, Host};
use log::{Log, Record};
use nix::System;
use tracing::{info, warn};

use super::switch::Launcher;
use super::trial::{self, POLL, Phase, Trial};
use super::{Paths, ready, spawn};
use crate::platform::{Platform, Reporter};
use crate::supervisor::Supervisor;

/// A NixOS host under systemd: its state directory, which records a switch's trial, the paths it
/// reads the host from, and the switch's launcher.
#[derive(Debug)]
pub(crate) struct Systemd {
    state: PathBuf,
    paths: Paths,
    launcher: Launcher,
}

impl Systemd {
    /// Returns the host whose state directory is the unit's `StateDirectory=`, read from NixOS's
    /// links.
    ///
    /// # Errors
    ///
    /// `$STATE_DIRECTORY` missing.
    pub(crate) fn new() -> Result<Self> {
        let state = super::state()?;
        Ok(Systemd {
            launcher: Launcher::new(state.clone()),
            state,
            paths: Paths::default(),
        })
    }

    /// Reads the host's links and the trial its state directory records, and returns what
    /// [`observed`] makes of them while a switch runs or not, as `switching` says, with the
    /// trial's bytes. A trial that fails to decode is read as such, with the reason.
    ///
    /// # Errors
    ///
    /// A link or the trial's file failing to read.
    fn observe(&self, switching: bool) -> Result<(Observed, Option<Vec<u8>>)> {
        let running = System::from_link(&self.paths.current)?;
        let booted = System::from_link(&self.paths.booted)?;
        let profile = System::from_link(&self.paths.profile)?;
        let bytes = trial::read(&self.state)?;
        let recorded = bytes.as_deref().map(|bytes| {
            Trial::decode(bytes).map_err(|error| format!("{:#}", anyhow::Error::from(error)))
        });
        let machine = Machine {
            running: &running,
            booted: &booted,
            profile: &profile,
            switching,
        };
        Ok((observed(&machine, recorded), bytes))
    }

    /// Returns the unconfirmed trial of the system the host runs, which awaits this process's
    /// confirmation, if the state directory records one.
    ///
    /// # Errors
    ///
    /// The trial failing to read or to decode, and the link failing to read.
    fn unconfirmed(&self) -> Result<Option<Trial>> {
        let Some(trial) = trial::recorded(&self.state)? else {
            return Ok(None);
        };
        let runs = System::from_link(&self.paths.current)? == trial.system;
        Ok((runs && trial.phase == Phase::Unconfirmed).then_some(trial))
    }

    /// Confirms `trial`, the unconfirmed trial of the system the host runs, through `reporter`:
    /// starts a transient unit as a switch starts ([`Launcher::version`]), then records the trial
    /// as confirmed, which the switch commits on, once a new fold of the log's `status` topic
    /// resolves, so the system reached the log, and while the host still runs the system.
    ///
    /// # Errors
    ///
    /// The unit failing to start, the fold failing, the link failing to read, and the trial
    /// failing to record.
    async fn confirm(&self, trial: &Trial, reporter: &Reporter<'_>) -> Result<()> {
        reporter.confirming(&trial.system);
        self.launcher.version(&trial.system).await?;
        reporter
            .log
            .fold(|(): &mut (), _: Record<Status>| {})
            .await?;
        if System::from_link(&self.paths.current)? != trial.system {
            return Ok(());
        }
        trial::record(&self.state, &trial.with(Phase::Confirmed))?;
        info!(system = %trial.system, "confirmed");
        Ok(())
    }

    /// Returns once the switch's unit has ended.
    ///
    /// # Errors
    ///
    /// systemd failing to answer.
    async fn ended(&self) -> Result<()> {
        while self.launcher.running().await? {
            tokio::time::sleep(POLL).await;
        }
        Ok(())
    }
}

/// The firmware's product name, which a Compute Engine instance reports as [`COMPUTE_ENGINE`].
const PRODUCT: &str = "/sys/class/dmi/id/product_name";

/// A Compute Engine instance's product name.
const COMPUTE_ENGINE: &str = "Google Compute Engine";

/// A Compute Engine instance's metadata server.
const METADATA_SERVER: &str = "http://169.254.169.254";

/// How long the metadata server has to answer.
const METADATA: Duration = Duration::from_secs(10);

/// Returns the instance's id the Compute Engine metadata server at `server` answers, within
/// [`METADATA`]. reqwest's client takes rustls's process default provider: aws-lc-rs is
/// installed as it unless one is.
///
/// # Errors
///
/// The request failing, or answered with a failure.
async fn instance_id(server: &str) -> reqwest::Result<String> {
    // An error is a default already installed, which stays.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let answer = reqwest::Client::new()
        .get(format!("{server}/computeMetadata/v1/instance/id"))
        .header("Metadata-Flavor", "Google")
        .timeout(METADATA)
        .send()
        .await?
        .error_for_status()?;
    Ok(answer.text().await?.trim().to_owned())
}

impl Platform for Systemd {
    fn state(&self) -> &Path {
        &self.state
    }

    /// Returns [`Credential::PATH`], the credential on the ESP that `locket.service` loads.
    fn credential(&self) -> Option<&Path> {
        Some(Path::new(Credential::<Host>::PATH))
    }

    fn ready(&self) -> Result<()> {
        ready()
    }

    /// Returns a Compute Engine instance's id, which its metadata server answers and an instance
    /// made again from a disk's snapshot does not share; none on another machine, by its
    /// firmware's product name.
    async fn machine(&self) -> Result<Option<String>> {
        let product = fs_err::read_to_string(PRODUCT).unwrap_or_default();
        if product.trim() != COMPUTE_ENGINE {
            return Ok(None);
        }
        let id = instance_id(METADATA_SERVER).await;
        Ok(Some(id.context("failed to read the instance's id")?))
    }

    /// Spawns into `tasks` the journal's forwarder and the check of what the host keeps.
    fn spawn(&self, tasks: &mut Supervisor, log: &Log, folds: &Folds) {
        spawn(tasks, log, folds, &self.state);
    }

    /// Observes the host, appends each failure the log is missing, and removes the trial the
    /// observation settled while the state directory still holds it.
    ///
    /// While a switch runs, returns at once when its trial is of the system the host runs and
    /// awaits this process's confirmation, which the reconcile's switch gives
    /// ([`Platform::switch`]); otherwise waits for the switch to end, or for its reload of the
    /// process, and observes again. Then appends the `Status` of the system the host runs once
    /// the host has committed it.
    async fn report(&self, reporter: &mut Reporter<'_>) -> Result<System> {
        loop {
            let switching = self.launcher.running().await?;
            let (observed, bytes) = self.observe(switching)?;
            for failure in &observed.failures {
                reporter.append(failure).await?;
            }
            if observed.settled && trial::read(&self.state)? == bytes {
                trial::remove(&self.state)?;
            }
            if switching && !observed.unconfirmed {
                self.ended().await?;
                info!("switch ended");
                continue;
            }
            let running = System::from_link(&self.paths.current)?;
            if observed.committed == running {
                reporter.append(&Status::new(running, Ok(()))).await?;
            }
            return Ok(observed.committed);
        }
    }

    /// While a switch runs, confirms its trial when it is of the system the host runs and awaits
    /// this process's confirmation ([`Systemd::confirm`]), whatever `system` is, and waits for
    /// the switch to end, returning if it switched to `system`. Otherwise starts the switch to
    /// `system` ([`Launcher::start`]), and returns once it has ended with a trial recorded, whose
    /// failure [`Platform::report`] appends.
    ///
    /// # Errors
    ///
    /// systemd failing to answer, the confirmation failing, the switch failing to start, and the
    /// switch ending without a trial, as one that fails to record it on a full disk does; it
    /// activated nothing, and the reconcile's backoff starts it again.
    async fn switch(
        &self,
        system: &System,
        reporter: &mut Reporter<'_>,
    ) -> Result<Result<(), String>> {
        if self.launcher.running().await? {
            if let Some(trial) = self.unconfirmed()? {
                self.confirm(&trial, reporter).await?;
            }
            self.ended().await?;
            let ended = trial::recorded(&self.state)?;
            if ended.is_some_and(|trial| trial.system == *system) {
                return Ok(Ok(()));
            }
        }
        self.launcher.start(system).await?;
        self.ended().await?;
        if trial::read(&self.state)?.is_none() {
            bail!("switch to `{system}` recorded no trial");
        }
        Ok(Ok(()))
    }

    /// Records `error`'s chain as why this process has not confirmed the trial the state
    /// directory records, while it is unconfirmed; a failure to record it is logged.
    fn failed(&self, error: &anyhow::Error) {
        let unconfirmed = trial::recorded(&self.state)
            .is_ok_and(|trial| trial.is_some_and(|trial| trial.phase == Phase::Unconfirmed));
        if !unconfirmed {
            return;
        }
        if let Err(unrecorded) = trial::record_reason(&self.state, &format!("{error:#}")) {
            let unrecorded = format!("{unrecorded:#}");
            warn!(
                error = unrecorded,
                "failed to record why the trial is unconfirmed"
            );
        }
    }
}

/// What a host's last boot and switch left for its process to settle.
#[derive(Debug, PartialEq, Eq)]
struct Observed {
    /// The system the host has committed: the one it runs, once its profile names it or the host
    /// booted it, and otherwise the one its profile names.
    committed: System,
    /// The failed boot and the failed switch, each to append when the log is missing it.
    failures: Vec<Status>,
    /// Whether the host runs the system of an unconfirmed trial, which the reconcile's switch
    /// confirms while the trial's switch runs and switches to again once it has ended.
    unconfirmed: bool,
    /// Whether the trial is settled, and removed once its failure is appended: its switch failed
    /// or was cut short, or its system is committed.
    settled: bool,
}

/// What [`observed`] reads of the machine: the system the host runs, the system it booted and
/// the system its profile names, and whether a switch runs.
#[derive(Debug, Clone, Copy)]
struct Machine<'a> {
    running: &'a System,
    booted: &'a System,
    profile: &'a System,
    switching: bool,
}

/// Returns what `machine`'s last boot and the switch whose trial is `recorded` leave the host to
/// settle; `recorded` is the reason where the trial failed to decode.
///
/// - The host booted the system it runs while the profile names another, and no trial of the
///   running system is recorded: the boot loader fell back from the profile's system, a failure.
///   A recorded trial means a switch activated the system again, as one back to it does.
/// - An unconfirmed trial of the running system awaits this process's confirmation, which the
///   reconcile's switch gives, and the switch's next try once its switch has ended.
/// - While a switch runs, any other trial is left to it.
/// - Once no switch runs, an unconfirmed trial of another system is a switch that did not
///   complete, and a failed trial is its failure. A confirmed trial is settled once the profile
///   names its system; while the host runs it uncommitted, its switch ended before its commit
///   and the trial is left; once the host runs another system, the switch did not commit it.
/// - A trial that failed to decode is a failure of the running system.
///
/// The committed system is the running one where the profile names it or the host booted it,
/// and otherwise the profile's. Under an unconfirmed trial of the running system it is the
/// profile's, or the booted one where the profile names the trial's system, as after the boot
/// loader fell back from it.
fn observed(machine: &Machine<'_>, recorded: Option<Result<Trial, String>>) -> Observed {
    let Machine {
        running,
        booted,
        profile,
        switching,
    } = *machine;
    let mut observed = Observed {
        committed: running.clone(),
        failures: Vec::new(),
        unconfirmed: false,
        settled: false,
    };
    let switched = matches!(&recorded, Some(Ok(trial)) if trial.system == *running);
    if booted == running && profile != booted && !switched {
        let failure = format!("boot loader fell back to {booted}");
        observed
            .failures
            .push(Status::new(profile.clone(), Err(failure)));
    }
    match recorded {
        None => {}
        Some(Err(error)) => {
            let unread = format!("failed to read the trial: {error}");
            observed
                .failures
                .push(Status::new(running.clone(), Err(unread)));
            observed.settled = true;
        }
        Some(Ok(trial)) => {
            let runs = trial.system == *running;
            match trial.phase {
                Phase::Unconfirmed if runs => observed.unconfirmed = true,
                _ if switching => {}
                Phase::Confirmed if trial.system == *profile => observed.settled = true,
                Phase::Confirmed if runs => {}
                Phase::Unconfirmed | Phase::Confirmed | Phase::Failed(_) => {
                    observed.failures.push(trial.failure());
                    observed.settled = true;
                }
            }
        }
    }
    if observed.unconfirmed {
        observed.committed = if profile == running { booted } else { profile }.clone();
    } else if running != profile && running != booted {
        observed.committed = profile.clone();
    }
    observed
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::symlink;

    use std::sync::Arc;

    use control::job::{Job, Run, State, Target};
    use control::{Build, Closure, Declaration, Grant, Progresses, Roles, Stage, Topology, Unit};
    use identity::{Id, Name};
    use log::Batch;
    use log::server::Server;
    use net::Endpoint;
    use nix::StorePath;
    use tokio::sync::watch;

    use super::*;
    use crate::converge::{Converge, Installer};
    use crate::progress::Appender;
    use crate::systemd::{CONFIRM_UNIT, SWITCH_UNIT, manager};
    use crate::testing::{endpoint, led};

    /// Returns the system at a store path named `name`.
    fn named(name: &str) -> System {
        let path = format!("/nix/store/{}-{name}", "a".repeat(32));
        nix::test_utils::system(path.parse::<StorePath>().expect("a store path"))
    }

    // An instance's id is what its metadata server answers a request flavoured `Google`, in a
    // process that installed no TLS provider of its own.
    #[tokio::test]
    async fn an_instances_id_is_its_metadata_servers_answer() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/computeMetadata/v1/instance/id"))
            .and(header("Metadata-Flavor", "Google"))
            .respond_with(ResponseTemplate::new(200).set_body_string("4711\n"))
            .mount(&server)
            .await;
        let id = instance_id(&server.uri()).await.expect("the instance's id");
        assert_eq!(id, "4711");
    }

    // Each observation of a host's links and its trial is settled one way. A boot the boot
    // loader fell back to, and a switch that failed, was cut short, or went uncommitted before a
    // reboot, are failures to append. A trial of the running system awaits its confirmation, and
    // once confirmed, its commit. The host has committed the system it runs once the profile
    // names it or the host booted it, and until then the one its profile names; the system of an
    // unconfirmed trial it has not committed. A trial that
    // fails to decode is a failure of its own. While a switch runs, its trial awaits only its
    // confirmation.
    #[test]
    fn observation_settles_each_boot_and_trial() {
        let (old, new) = (named("old"), named("new"));
        let at = |running, booted, profile| Machine {
            running,
            booted,
            profile,
            switching: false,
        };
        let switching = |running, booted, profile| Machine {
            switching: true,
            ..at(running, booted, profile)
        };
        let unconfirmed = Trial::new(new.clone());
        let confirmed = unconfirmed.with(Phase::Confirmed);
        let failed = unconfirmed.with(Phase::Failed("exit 1".into()));
        let observation =
            |committed: &System, failures: &[&Trial], unconfirmed, settled| Observed {
                committed: committed.clone(),
                failures: failures.iter().map(|trial| trial.failure()).collect(),
                unconfirmed,
                settled,
            };
        let recorded = |trial: &Trial| Some(Ok(trial.clone()));

        // A host that runs the system it booted and its profile names.
        assert_eq!(
            observed(&at(&old, &old, &old), None),
            observation(&old, &[], false, false)
        );
        // The boot loader fell back from the profile's system.
        let fallen = observed(&at(&old, &old, &new), None);
        assert_eq!((&fallen.committed, fallen.settled), (&old, false));
        assert_eq!(fallen.failures.len(), 1);
        assert_eq!(fallen.failures[0].system, new);
        // A trial under way: activated, and neither confirmed nor committed, which the reconcile
        // switches to again.
        assert_eq!(
            observed(&at(&new, &old, &old), recorded(&unconfirmed)),
            observation(&old, &[], true, false)
        );
        // A reboot during the trial, or a switch cut short before it activated the system.
        assert_eq!(
            observed(&at(&old, &old, &old), recorded(&unconfirmed)),
            observation(&old, &[&unconfirmed], false, true)
        );
        // A failed switch, back on the system from before it, and one whose way back failed.
        assert_eq!(
            observed(&at(&old, &old, &old), recorded(&failed)),
            observation(&old, &[&failed], false, true)
        );
        assert_eq!(
            observed(&at(&new, &old, &old), recorded(&failed)),
            observation(&old, &[&failed], false, true)
        );
        // A confirmed trial whose switch is committing, or was killed before it committed.
        assert_eq!(
            observed(&at(&new, &old, &old), recorded(&confirmed)),
            observation(&old, &[], false, false)
        );
        // A reboot before the commit: the system was confirmed and never committed.
        assert_eq!(
            observed(&at(&old, &old, &old), recorded(&confirmed)),
            observation(&old, &[&confirmed], false, true)
        );
        // A committed trial: the profile names the system.
        assert_eq!(
            observed(&at(&new, &old, &new), recorded(&confirmed)),
            observation(&new, &[], false, true)
        );
        // A switch under way: its trial is the switch's until it ends, bar its confirmation.
        assert_eq!(
            observed(&switching(&old, &new, &new), recorded(&unconfirmed)),
            observation(&new, &[], false, false)
        );
        assert_eq!(
            observed(&switching(&old, &old, &old), recorded(&failed)),
            observation(&old, &[], false, false)
        );
        assert_eq!(
            observed(&switching(&new, &old, &old), recorded(&unconfirmed)),
            observation(&old, &[], true, false)
        );
        // A trial of the system the host booted, while the profile names another: a switch back
        // to it, not a boot the boot loader fell back to.
        let back = Trial::new(old.clone());
        assert_eq!(
            observed(&switching(&old, &old, &new), recorded(&back)),
            observation(&new, &[], true, false)
        );
        // A trial of the system the profile names, after the boot loader fell back from it: the
        // host has committed the system it booted.
        assert_eq!(
            observed(&switching(&new, &old, &new), recorded(&unconfirmed)),
            observation(&old, &[], true, false)
        );
        // A trial that fails to decode.
        let unread = observed(&at(&old, &old, &old), Some(Err("a version".into())));
        assert_eq!((&unread.committed, unread.settled), (&old, true));
        assert_eq!(unread.failures.len(), 1);
        assert_eq!(unread.failures[0].system, old);
    }

    /// A host in a temporary directory: its links, each to a store path of this machine, its
    /// state directory, its log, its endpoint, an operator's, and a fake systemd's manager.
    struct Fixture {
        dir: tempfile::TempDir,
        server: Server,
        host: Id<Host>,
        endpoint: Endpoint,
        operator: Endpoint,
        systemd: manager::fake::Fake,
        manager: manager::Manager,
    }

    impl Fixture {
        /// Returns a host that runs `running`, and booted and has committed `old`, on which no
        /// switch's unit runs.
        async fn new(running: &Path, old: &Path) -> Fixture {
            let dir = tempfile::tempdir().expect("a directory");
            for name in ["state", "log"] {
                fs_err::create_dir(dir.path().join(name)).expect("a directory");
            }
            for (link, target) in [("current", running), ("booted", old), ("profile", old)] {
                symlink(target, dir.path().join(link)).expect("a link");
            }
            let (systemd, manager) = manager::fake::manager().await;
            let host = endpoint(1).await;
            let server = led(&dir.path().join("log"), &host).await;
            Fixture {
                dir,
                server,
                host: host.id().to_string().parse().expect("an id"),
                endpoint: host,
                operator: endpoint(9).await,
                systemd,
                manager,
            }
        }

        fn state(&self) -> PathBuf {
            self.dir.path().join("state")
        }

        fn log(&self) -> Log {
            self.server.client(&self.endpoint)
        }

        /// Points the link `name` at `target`.
        fn link(&self, name: &str, target: &Path) {
            fs_err::remove_file(self.dir.path().join(name)).expect("the link");
            symlink(target, self.dir.path().join(name)).expect("a link");
        }

        /// Returns this host's platform, reading the host's links and reaching the fake systemd.
        fn systemd(&self) -> Systemd {
            let path = |name| self.dir.path().join(name);
            Systemd {
                state: self.state(),
                paths: Paths {
                    current: path("current"),
                    booted: path("booted"),
                    profile: path("profile"),
                },
                launcher: Launcher::new(self.state()).with_manager(self.manager.clone()),
            }
        }

        /// Returns the converge task of this host on `systemd`, whose nix daemon is at `socket`.
        async fn converge(&self, systemd: Systemd, socket: &Path) -> Converge<Systemd> {
            let log = self.log();
            Converge {
                host: self.host,
                writer: log.writer(),
                progress: Appender::spawn(&log),
                installer: Installer {
                    endpoint: self.endpoint.clone(),
                    store: blob::Store::memory(&self.endpoint),
                    socket: socket.to_owned(),
                },
                platform: Arc::new(systemd),
                reloads: watch::channel(()).1,
                folds: self.folds().await,
                log,
            }
        }

        /// Reports through `systemd` ([`Platform::report`]) on `folds`, and returns the system the
        /// host has committed.
        async fn report(&self, systemd: &mut Systemd, folds: &mut Folds) -> System {
            let log = self.log();
            let writer = log.writer();
            let mut reporter = Reporter {
                host: self.host,
                writer: &writer,
                folds,
                log: &log,
                progress: &Appender::spawn(&log),
            };
            systemd.report(&mut reporter).await.expect("the report")
        }

        /// Appends `status` as this host on `folds` ([`Reporter::append`]).
        async fn append(&self, folds: &mut Folds, status: &Status) {
            let log = self.log();
            let writer = log.writer();
            let mut reporter = Reporter {
                host: self.host,
                writer: &writer,
                folds,
                log: &log,
                progress: &Appender::spawn(&log),
            };
            reporter.append(status).await.expect("the status");
        }

        /// Switches through `systemd` ([`Platform::switch`]) on `folds` to `system`.
        async fn switch(
            &self,
            systemd: &Systemd,
            folds: &mut Folds,
            system: &System,
        ) -> Result<Result<(), String>> {
            let log = self.log();
            let writer = log.writer();
            let mut reporter = Reporter {
                host: self.host,
                writer: &writer,
                folds,
                log: &log,
                progress: &Appender::spawn(&log),
            };
            systemd.switch(system, &mut reporter).await
        }

        /// Returns the trial the state directory records.
        fn trial(&self) -> Option<Trial> {
            trial::recorded(&self.state()).expect("the trial")
        }

        /// Appends, as an operator, a `Declaration` that names this host alone, with a builder,
        /// and `target` as its system, then the builder's run that built it, and returns the
        /// declaration's record.
        async fn declaration(&self, target: &System) -> Record<Declaration> {
            let name: Name = "host".parse().expect("a name");
            let roles = Roles::new(vec![name.clone()]).expect("the roles");
            let drv_path: StorePath = format!("{}.drv", target.store_path())
                .parse()
                .expect("a path");
            let out = target.store_path().clone();
            let closure = Closure::from(iroh_blobs::Hash::new(b"derivation"));
            let build = Build {
                derivation: nix::test_utils::derivation(drv_path.clone(), out.clone()),
                closure,
                platform: nix::Platform::CURRENT,
            };
            let builder = Unit {
                host: self.host,
                name: Unit::BUILDER.parse().expect("a name"),
                id: self.operator.id().to_string().parse().expect("an id"),
                grant: Grant::default(),
            };
            let hosts = BTreeMap::from([(name, self.host)]);
            let topology = Topology::new(hosts, roles, vec![builder]).expect("a topology");
            let builds = BTreeMap::from([(self.host, build)]);
            let payload = Declaration::new(topology, builds).expect("a declaration");
            let writer = self.server.client(&self.operator).writer();
            let appended = writer.commit(Batch::new().put(&payload)).await;
            let offset = appended.expect("the declaration").start;
            // The run of the builder, the operator's endpoint here, that built the system.
            let job = Job::Submitted {
                platform: nix::Platform::CURRENT,
                targets: vec![Target {
                    derivation: nix::test_utils::derivation(drv_path, out),
                    closure,
                }],
            };
            let job = writer
                .commit(Batch::new().put(&job))
                .await
                .expect("the job")
                .start;
            let taken = Run {
                job,
                state: State::Taken,
            };
            let built = Run {
                job,
                state: State::Finished {
                    log: iroh_blobs::Hash::EMPTY,
                    result: Ok(vec![Closure::from(iroh_blobs::Hash::new(b"system"))]),
                },
            };
            let runs = writer.commit(Batch::new().put(&taken).put(&built)).await;
            runs.expect("the runs");
            Record {
                offset,
                time: "2026-11-18T09:00:00Z".parse().expect("a time"),
                author: self.operator.id(),
                payload,
            }
        }

        /// Returns the folds of the log.
        async fn folds(&self) -> Folds {
            Folds::fold(&self.log()).await.expect("the folds")
        }

        /// Returns each `Status` the log holds.
        async fn statuses(&self) -> Vec<Status> {
            let folded = self.log().fold(Vec::<Record<Status>>::push).await;
            let records = folded.expect("the fold");
            let records = records.borrow();
            records
                .iter()
                .map(|record| record.payload.clone())
                .collect()
        }

        /// Returns the system this host moves to from `committed` ([`Ref::next`]).
        fn target(&self, folds: &Folds, committed: &System) -> Option<System> {
            let next = folds.borrow().next(self.host, committed);
            next.map(|(system, _)| system)
        }
    }

    /// Returns once `holds` holds, read every few milliseconds.
    async fn until(mut holds: impl FnMut() -> bool) {
        let held = async {
            while !holds() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), held)
            .await
            .expect("the condition within 30 s");
    }

    /// Returns two directories this machine's store holds, as the systems of a test.
    fn systems() -> (PathBuf, PathBuf) {
        let mut held = nix::test_utils::held_directories();
        let first = held.next().expect("a store path");
        (first, held.next().expect("a second store path"))
    }

    // A switch killed once its trial was confirmed, before it committed: the daemon appends no
    // `Status` of the system nobody committed, successful or failed, and its target is the system
    // again, so the switch is started again by itself. Once a switch of the system has failed,
    // the host waits, and the `Declaration` a repeated `deploy` appends makes it the target again.
    #[tokio::test]
    async fn confirmed_trial_whose_switch_ended_uncommitted_is_switched_to_again() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old).await;
        let running = System::from_link(&new).expect("a system");
        let confirmed = Trial::new(running.clone()).with(Phase::Confirmed);
        trial::record(&host.state(), &confirmed).expect("a trial");
        let mut systemd = host.systemd();
        host.declaration(&running).await;
        let mut folds = host.folds().await;

        let committed = host.report(&mut systemd, &mut folds).await;
        assert_eq!(host.trial(), Some(confirmed));
        assert_eq!(host.statuses().await, []);
        assert_eq!(host.target(&folds, &committed), Some(running.clone()));

        let failed = Status::new(running.clone(), Err("exit 1".to_owned()));
        host.append(&mut folds, &failed).await;
        assert_eq!(host.target(&folds, &committed), None);
        host.declaration(&running).await;
        let deployed = folds.wait_for(|folds| folds.failure(host.host).is_none());
        deployed.await.expect("the fold");
        assert_eq!(host.target(&folds, &committed), Some(running));
    }

    // A switch under way whose unconfirmed trial is of the system the host runs is confirmed by
    // the reconcile, once it has reached the switch as the next deploy does: a reconcile that
    // fails to reach the nix daemon confirms nothing and records why beside the trial, and the
    // next, once the daemon answers, starts a transient unit, confirms the trial with a
    // `Progress`, and once the switch has committed and ended, removes the trial and appends the
    // system's `Status`.
    #[tokio::test]
    async fn trial_is_confirmed_by_the_reconcile_that_reaches_its_switch() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old).await;
        let running = System::from_link(&new).expect("a system");
        let unconfirmed = Trial::new(running.clone());
        trial::record(&host.state(), &unconfirmed).expect("a trial");
        host.systemd.run(SWITCH_UNIT);
        let declaration = host.declaration(&running).await;
        let log = host.log();
        let socket = host.dir.path().join("nix");
        let mut converge = host.converge(host.systemd(), &socket).await;

        let unreached = converge.reconcile().await;
        let unreached = unreached.expect_err("no nix daemon");
        assert!(
            matches!(
                unreached.downcast_ref::<nix::Error>(),
                Some(nix::Error::Daemon(_))
            ),
            "{unreached:#}"
        );
        assert_eq!(host.trial(), Some(unconfirmed.clone()));
        let reason = trial::reason(&host.state()).expect("the reason");
        assert_eq!(reason, Some(format!("{unreached:#}")));
        assert!(host.systemd.started().is_empty());

        let store = nix::test_utils::Store::serve(&socket);
        store.hold(running.store_path().clone());
        let progresses = log.fold(Progresses::insert).await.expect("the fold");
        let switch = async {
            until(|| host.trial() == Some(unconfirmed.with(Phase::Confirmed))).await;
            assert_eq!(host.systemd.started(), [CONFIRM_UNIT]);
            until(|| {
                let progresses = progresses.borrow();
                let progress = progresses.get(&declaration, host.host);
                progress.is_some_and(|progress| progress.payload.stage == Stage::Confirm)
            })
            .await;
            host.link("profile", &new);
            host.systemd.end(SWITCH_UNIT);
        };
        let (reconciled, ()) = tokio::join!(converge.reconcile(), switch);
        reconciled.expect("the reconcile");
        assert_eq!(host.trial(), None);
        assert_eq!(trial::reason(&host.state()).expect("no reason"), None);
        assert_eq!(host.statuses().await, [Status::new(running, Ok(()))]);
    }

    // A daemon whose call to systemd fails confirms nothing: neither one whose transient unit
    // systemd refuses to start, nor one that systemd no longer answers.
    #[tokio::test]
    async fn trial_stays_unconfirmed_while_systemd_refuses_a_call() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old).await;
        let running = System::from_link(&new).expect("a system");
        let unconfirmed = Trial::new(running.clone());
        trial::record(&host.state(), &unconfirmed).expect("a trial");
        host.systemd.run(SWITCH_UNIT);
        let mut systemd = host.systemd();
        host.declaration(&running).await;
        let mut folds = host.folds().await;
        let committed = host.report(&mut systemd, &mut folds).await;
        assert_eq!(host.target(&folds, &committed), Some(running.clone()));

        host.systemd.run(CONFIRM_UNIT);
        let refused = host.switch(&systemd, &mut folds, &running).await;
        let refused = refused.expect_err("a unit of the name runs");
        assert!(
            refused.downcast_ref::<zbus::Error>().is_some(),
            "{refused:#}"
        );
        assert_eq!(host.trial(), Some(unconfirmed.clone()));

        host.systemd.end(CONFIRM_UNIT);
        host.systemd.refuse();
        let refused = host.switch(&systemd, &mut folds, &running).await;
        let refused = refused.expect_err("systemd refuses");
        assert!(
            refused.downcast_ref::<zbus::Error>().is_some(),
            "{refused:#}"
        );
        assert_eq!(host.trial(), Some(unconfirmed));
        assert_eq!(host.statuses().await, []);
    }

    // A switch to another system, as a newer `Declaration` names, confirms the trial under way
    // all the same, waits for its switch to end, and then starts its own.
    #[tokio::test]
    async fn switch_to_another_system_confirms_the_trial_under_way_first() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old).await;
        let running = System::from_link(&new).expect("a system");
        let other = System::from_link(&old).expect("a system");
        let unconfirmed = Trial::new(running.clone());
        trial::record(&host.state(), &unconfirmed).expect("a trial");
        host.systemd.run(SWITCH_UNIT);
        let systemd = host.systemd();
        host.declaration(&other).await;
        let mut folds = host.folds().await;

        let switches = async {
            until(|| host.trial() == Some(unconfirmed.with(Phase::Confirmed))).await;
            host.systemd.end(SWITCH_UNIT);
            until(|| host.systemd.started().len() == 2).await;
            host.systemd.end(SWITCH_UNIT);
        };
        let (switched, ()) = tokio::join!(host.switch(&systemd, &mut folds, &other), switches);
        assert_eq!(switched.expect("the switch"), Ok(()));
        assert_eq!(host.systemd.started(), [CONFIRM_UNIT, SWITCH_UNIT]);
    }

    // A committed trial, as the switch's reload after its commit finds it, and as the process
    // finds it once the unit of a switch whose last reload failed has ended: the process removes
    // the trial and appends the successful `Status` of the system.
    #[tokio::test]
    async fn committed_trial_is_removed_and_its_system_reported() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old).await;
        let running = System::from_link(&new).expect("a system");
        let confirmed = Trial::new(running.clone()).with(Phase::Confirmed);
        trial::record(&host.state(), &confirmed).expect("a trial");
        host.link("profile", &new);
        let mut systemd = host.systemd();
        host.declaration(&running).await;
        let mut folds = host.folds().await;

        let committed = host.report(&mut systemd, &mut folds).await;
        assert_eq!(trial::read(&host.state()).expect("no trial"), None);
        assert_eq!(host.statuses().await, [Status::new(running, Ok(()))]);
        assert_eq!(host.target(&folds, &committed), None);
    }

    // A trial that fails to decode is a failed `Status` of the system the host runs and is
    // removed: the process starts, and its next switch records a trial of its own.
    #[tokio::test]
    async fn trial_that_fails_to_decode_is_a_failed_status() {
        let (old, _) = systems();
        let host = Fixture::new(&old, &old).await;
        let running = System::from_link(&old).expect("a system");
        fs_err::write(host.state().join("trial"), [0xff; 8]).expect("a file");
        let mut systemd = host.systemd();
        host.declaration(&running).await;
        let mut folds = host.folds().await;

        host.report(&mut systemd, &mut folds).await;
        assert_eq!(trial::read(&host.state()).expect("no trial"), None);
        let appended = host.statuses().await;
        assert_eq!(appended.len(), 2, "{appended:?}");
        assert_eq!(appended[0].system, running);
        assert!(appended[0].result.is_err(), "{:?}", appended[0]);
        assert_eq!(appended[1], Status::new(running, Ok(())));
    }

    // A switch that ends without recording its trial, as one that fails to write it on a full
    // disk does, activated nothing: the switch fails, which the reconcile's backoff starts again,
    // and nothing is appended. The switch is started as systemd's transient unit.
    #[tokio::test]
    async fn switch_that_ends_without_its_trial_fails() {
        let (old, new) = systems();
        let host = Fixture::new(&old, &old).await;
        let running = System::from_link(&old).expect("a system");
        let target = System::from_link(&new).expect("a system");
        let mut systemd = host.systemd();
        host.declaration(&target).await;
        let mut folds = host.folds().await;
        let committed = host.report(&mut systemd, &mut folds).await;
        assert_eq!(host.target(&folds, &committed), Some(target.clone()));

        let ends = async {
            until(|| !host.systemd.started().is_empty()).await;
            host.systemd.end(SWITCH_UNIT);
        };
        let (switched, ()) = tokio::join!(host.switch(&systemd, &mut folds, &target), ends);
        switched.expect_err("no trial");
        assert_eq!(host.systemd.started(), [SWITCH_UNIT]);
        assert_eq!(host.statuses().await, [Status::new(running, Ok(()))]);
        assert_eq!(host.target(&folds, &committed), Some(target));
    }
}
