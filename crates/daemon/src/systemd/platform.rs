//! [`Systemd`]: a NixOS host's [`Platform`] under systemd.
//!
//! The process reports what the host's boot and its last switch left ([`observed`]). The
//! observation reads the links to the system the host runs, the system it booted and the system
//! its profile names ([`Paths`]), the trial the state directory records, and whether a switch
//! runs, whose trial it then leaves to the switch but for its confirmation. The process appends
//! each failure the log is missing and removes the trial it settled, confirms an unconfirmed trial
//! of the system it runs once a new fold of the log resolves, waits for a switch under way and
//! observes again what it left, and appends the `Status` of the system the host runs once that
//! system is committed. Its switch starts `locket switch` as a transient unit ([`Launcher`]),
//! which records its trial, and waits for it to end.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use identity::Format as _;
use iroh::protocol::RouterBuilder;
use log::{Log, Record};
use nix::System;
use protocol::{Folds, Status};
use tokio::task::JoinSet;
use tracing::info;

use super::switch::Launcher;
use super::{Paths, diagnostics, journal, ready};
use crate::platform::{Platform, Reporter};
use crate::trial::{self, POLL, Phase, Trial};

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

    /// Records `trial`, of the system the host runs, as confirmed, which the switch commits on,
    /// once a new fold of `log`'s `status` topic resolves, so the system reached the log, and
    /// while the host still runs the system.
    ///
    /// # Errors
    ///
    /// The fold failing, the link failing to read, and the trial failing to record.
    async fn confirm(&self, trial: &Trial, log: &Log) -> Result<()> {
        log.fold(|(): &mut (), _: Record<Status>| {}).await?;
        if System::from_link(&self.paths.current)? != trial.system {
            return Ok(());
        }
        trial::record(&self.state, &trial.with(Phase::Confirmed))?;
        info!(system = %trial.system, "confirmed");
        Ok(())
    }
}

/// The firmware's product name, which a Compute Engine instance reports as [`COMPUTE_ENGINE`].
const PRODUCT: &str = "/sys/class/dmi/id/product_name";

/// A Compute Engine instance's product name.
const COMPUTE_ENGINE: &str = "Google Compute Engine";

/// A Compute Engine instance's id, as its metadata server answers it.
const INSTANCE_ID: &str = "http://169.254.169.254/computeMetadata/v1/instance/id";

/// How long the metadata server has to answer.
const METADATA: Duration = Duration::from_secs(10);

/// The host's credential on its ESP, which `locket.service` loads as `locket`.
const CREDENTIAL: &str = "/boot/locket";

impl Platform for Systemd {
    fn state(&self) -> &Path {
        &self.state
    }

    /// Returns `/boot/locket`, the credential on the ESP that `locket.service` loads.
    fn credential(&self) -> Option<&Path> {
        Some(Path::new(CREDENTIAL))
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
        let id = async {
            reqwest::Client::new()
                .get(INSTANCE_ID)
                .header("Metadata-Flavor", "Google")
                .timeout(METADATA)
                .send()
                .await?
                .error_for_status()?
                .text()
                .await
        };
        let id = id.await.context("failed to read the instance's id")?;
        Ok(Some(id.trim().to_owned()))
    }

    fn diagnostics(&self, tasks: &mut JoinSet<Result<Infallible>>, log: &Log, folds: &Folds) {
        diagnostics(tasks, log, &self.state, folds);
    }

    /// Returns `router` answering queries of the system journal ([`journal::Server`]).
    fn journal(&self, router: RouterBuilder) -> RouterBuilder {
        router.accept(protocol::journal::ALPN, journal::Server)
    }

    /// Observes the host, each append once the status fold holds the one before: appends each
    /// failure the log is missing, removes the trial the observation settled while the state
    /// directory still holds it, and confirms the trial of the system the host runs
    /// ([`Systemd::confirm`]). While a switch runs, waits for it to end, which its reload of the
    /// process otherwise cuts short, and observes again. Then appends the `Status` of the system
    /// the host runs once the host has committed it.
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
            if let Some(trial) = &observed.confirm {
                reporter.confirming(&trial.system);
                self.confirm(trial, reporter.log).await?;
            }
            if switching {
                while self.launcher.running().await? {
                    tokio::time::sleep(POLL).await;
                }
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

    /// Starts the switch to `system` ([`Launcher::start`]), and returns once it has ended with a
    /// trial recorded, whose failure [`Platform::report`] appends.
    ///
    /// # Errors
    ///
    /// The switch failing to start, and ending without a trial, as one that fails to record it on
    /// a full disk does, which activated nothing and which the reconcile's backoff starts again.
    async fn switch(&self, system: &System) -> Result<Result<(), String>> {
        self.launcher.start(system).await?;
        while self.launcher.running().await? {
            tokio::time::sleep(POLL).await;
        }
        if trial::read(&self.state)?.is_none() {
            bail!("switch to `{system}` recorded no trial");
        }
        Ok(Ok(()))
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
    /// The trial of the running system that awaits this process's confirmation.
    confirm: Option<Trial>,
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

/// Returns what `machine`'s last boot and the switch whose trial is `recorded`, or failed to
/// decode for the reason given, leave the host to settle. A function of these values alone, each
/// of which [`Systemd::observe`] reads.
///
/// A boot of the system the host runs, when the profile names another, is the boot loader
/// falling back from the profile's system. An unconfirmed trial of the running system awaits
/// this process's confirmation. While a switch runs, its trial is otherwise left for the switch:
/// the process observes again once the switch has ended. Once no switch runs, an unconfirmed
/// trial of any other system is a switch that did not complete, and a failed trial is its
/// failure. A confirmed trial is settled once the profile names its system; while the host runs
/// the system uncommitted its switch has ended before its commit, which converge tells apart;
/// and once the host runs another system the switch did not commit it. A trial that failed to
/// decode is a failure of the system the host runs, which names no switch.
///
/// The host has committed the system it runs once the profile names it or the host booted it,
/// and otherwise the system the profile names.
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
        confirm: None,
        settled: false,
    };
    if booted == running && profile != booted {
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
                Phase::Unconfirmed if runs => observed.confirm = Some(trial),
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
    if running != profile && running != booted {
        observed.committed = profile.clone();
    }
    observed
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::symlink;

    use identity::{EndpointId, Host, Id, Name, SecretKey};
    use iroh::endpoint::presets;
    use iroh::{Endpoint, RelayMode};
    use log::Batch;
    use log::server::Server;
    use nix::StorePath;
    use protocol::{Build, Closure, Declaration, Deploy, Roles, Topology};

    use super::*;
    use crate::systemd::manager;
    use crate::tasks::progress::Appender;
    use crate::tasks::report;

    /// Returns the system at a store path named `name`.
    fn named(name: &str) -> System {
        let path = format!("/nix/store/{}-{name}", "a".repeat(32));
        nix::test_utils::system(path.parse::<StorePath>().expect("a store path"))
    }

    // Each observation of a host's links and its trial is settled one way. A boot the boot
    // loader fell back to, and a switch that failed, was cut short, or went uncommitted before a
    // reboot, are failures to append. A trial of the running system awaits its confirmation, and
    // once confirmed, its commit. The host has committed the system it runs once the profile
    // names it or the host booted it, and until then the one its profile names. A trial that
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
            |committed: &System, failures: &[&Trial], confirm: Option<&Trial>, settled| Observed {
                committed: committed.clone(),
                failures: failures.iter().map(|trial| trial.failure()).collect(),
                confirm: confirm.cloned(),
                settled,
            };
        let recorded = |trial: &Trial| Some(Ok(trial.clone()));

        // A host that runs the system it booted and its profile names.
        assert_eq!(
            observed(&at(&old, &old, &old), None),
            observation(&old, &[], None, false)
        );
        // The boot loader fell back from the profile's system.
        let fallen = observed(&at(&old, &old, &new), None);
        assert_eq!((&fallen.committed, fallen.settled), (&old, false));
        assert_eq!(fallen.failures.len(), 1);
        assert_eq!(fallen.failures[0].system, new);
        // A trial under way: activated, and neither confirmed nor committed.
        assert_eq!(
            observed(&at(&new, &old, &old), recorded(&unconfirmed)),
            observation(&old, &[], Some(&unconfirmed), false)
        );
        // A reboot during the trial, or a switch cut short before it activated the system.
        assert_eq!(
            observed(&at(&old, &old, &old), recorded(&unconfirmed)),
            observation(&old, &[&unconfirmed], None, true)
        );
        // A failed switch, back on the system from before it, and one whose way back failed.
        assert_eq!(
            observed(&at(&old, &old, &old), recorded(&failed)),
            observation(&old, &[&failed], None, true)
        );
        assert_eq!(
            observed(&at(&new, &old, &old), recorded(&failed)),
            observation(&old, &[&failed], None, true)
        );
        // A confirmed trial whose switch is committing, or was killed before it committed.
        assert_eq!(
            observed(&at(&new, &old, &old), recorded(&confirmed)),
            observation(&old, &[], None, false)
        );
        // A reboot before the commit: the system was confirmed and never committed.
        assert_eq!(
            observed(&at(&old, &old, &old), recorded(&confirmed)),
            observation(&old, &[&confirmed], None, true)
        );
        // A committed trial: the profile names the system.
        assert_eq!(
            observed(&at(&new, &old, &new), recorded(&confirmed)),
            observation(&new, &[], None, true)
        );
        // A switch under way: its trial is the switch's until it ends, bar its confirmation.
        assert_eq!(
            observed(&switching(&old, &new, &new), recorded(&unconfirmed)),
            observation(&new, &[], None, false)
        );
        assert_eq!(
            observed(&switching(&old, &old, &old), recorded(&failed)),
            observation(&old, &[], None, false)
        );
        assert_eq!(
            observed(&switching(&new, &old, &old), recorded(&unconfirmed)),
            observation(&old, &[], Some(&unconfirmed), false)
        );
        // A trial that fails to decode.
        let unread = observed(&at(&old, &old, &old), Some(Err("a version".into())));
        assert_eq!((&unread.committed, unread.settled), (&old, true));
        assert_eq!(unread.failures.len(), 1);
        assert_eq!(unread.failures[0].system, old);
    }

    /// A host in a temporary directory: its links, each to a store path of this machine, its
    /// state directory, the programs that stand for `systemd-run` and `systemctl` on Linux, and
    /// its log.
    struct Fixture {
        dir: tempfile::TempDir,
        server: Server,
        host: Id<Host>,
        endpoint: Endpoint,
        process: Endpoint,
        systemd: manager::fake::Fake,
        manager: manager::Manager,
    }

    /// Binds an endpoint under the key of `seed` on loopback alone, with relays disabled.
    async fn bound(seed: u8) -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[seed; 32]))
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .expect("a loopback address")
            .bind()
            .await
            .expect("an endpoint")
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
            let server = Server::open(dir.path().join("log"), |_: &EndpointId, _: &str| true);
            let endpoint = bound(1).await;
            Fixture {
                dir,
                server: server.expect("a log"),
                host: endpoint.id().to_string().parse().expect("an id"),
                endpoint,
                process: bound(9).await,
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

        /// Appends a `Declaration` that names this host, its own builder, and `target` as its
        /// system, then the host's `Deploy` of it, and returns the declaration's record: the
        /// log's first, as on a locket.
        async fn declaration(&self, target: &System) -> Record<Declaration> {
            let name: Name = "host".parse().expect("a name");
            let roles = Roles::new(vec![name.clone()], vec![name.clone()]).expect("the roles");
            let drv_path = format!("{}.drv", target.store_path());
            let build = Build {
                derivation: nix::test_utils::derivation(
                    drv_path.parse().expect("a store path"),
                    target.store_path().clone(),
                ),
                closure: Closure::from(*iroh_blobs::Hash::new(b"derivation").as_bytes()),
                builder: Some(self.host),
            };
            let hosts = BTreeMap::from([(name, self.host)]);
            let payload = Declaration::new(
                Topology::new(hosts, roles).expect("a topology"),
                BTreeMap::from([(self.host, build)]),
            )
            .expect("a declaration");
            let author = self.process.id();
            let appended = self
                .server
                .client(&self.process)
                .writer()
                .commit(Batch::new().put(&payload))
                .await;
            let record = Record {
                offset: appended.expect("the declaration").start,
                time: "2026-11-18T09:00:00Z".parse().expect("a time"),
                author,
                payload,
            };
            self.deploy(&record).await;
            record
        }

        /// Appends the host's successful `Deploy` for `declaration`.
        async fn deploy(&self, declaration: &Record<Declaration>) {
            let deploy = Deploy {
                host: self.host,
                declaration: declaration.offset,
                result: Ok(Closure::from(*iroh_blobs::Hash::new(b"system").as_bytes())),
            };
            let appended = self.log().writer().commit(Batch::new().put(&deploy)).await;
            appended.expect("the deploy");
        }

        /// Returns the folds of the log's `declaration`, `deploy` and `status` topics.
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
            let next = folds.borrow().next(self.host, committed, false);
            next.map(|(system, _)| system)
        }
    }

    /// Returns two directories this machine's store holds, as the systems of a test.
    fn systems() -> (PathBuf, PathBuf) {
        let mut held = fs_err::read_dir("/nix/store")
            .expect("this machine's store")
            .map(|entry| entry.expect("an entry").path())
            .filter(|path| path.is_dir() && path.to_string_lossy().parse::<StorePath>().is_ok());
        let first = held.next().expect("a store path");
        (first, held.next().expect("a second store path"))
    }

    // A switch killed once its trial was confirmed, before it committed: the process reports the
    // confirmation as a `Progress`, appends no `Status` of the system nobody committed, successful
    // or failed, and its target is the system again, so the switch is started again by itself.
    // Once a switch of the system has failed, the host waits, and the `Deploy` a repeated `deploy`
    // brings makes it the target again.
    #[tokio::test]
    async fn confirmed_trial_whose_switch_ended_uncommitted_is_switched_to_again() {
        let (old, new) = systems();
        let host = Fixture::new(&new, &old).await;
        let running = System::from_link(&new).expect("a system");
        let unconfirmed = Trial::new(running.clone());
        trial::record(&host.state(), &unconfirmed).expect("a trial");
        let mut systemd = host.systemd();
        let declaration = host.declaration(&running).await;
        let mut folds = host.folds().await;

        host.report(&mut systemd, &mut folds).await;
        let confirmed = unconfirmed.with(Phase::Confirmed);
        assert_eq!(
            trial::recorded(&host.state()).expect("a trial"),
            Some(confirmed),
            "the confirmation is a record the switch reads"
        );
        let log = host.log();
        let mut progresses = log
            .fold(protocol::Progresses::insert)
            .await
            .expect("the fold");
        let confirming = progresses.wait_for(|progresses| {
            let progress = folds.borrow().progress(progresses, host.host);
            progress.is_some_and(|progress| progress.payload.stage == protocol::Stage::Confirm)
        });
        tokio::time::timeout(log::ANSWER, confirming)
            .await
            .expect("the confirmation's progress")
            .expect("the fold");
        assert!(!systemd.launcher.running().await.expect("systemd answers"));
        let committed = host.report(&mut systemd, &mut folds).await;
        assert_eq!(host.statuses().await, []);
        assert_eq!(host.target(&folds, &committed), Some(running.clone()));

        let failed = Status::new(running.clone(), Err("exit 1".to_owned()));
        let writer = host.log().writer();
        let appended = report(host.host, &writer, &mut folds, &failed);
        appended.await.expect("the failure");
        assert_eq!(host.target(&folds, &committed), None);
        host.deploy(&declaration).await;
        let deployed = folds.wait_for(|folds| folds.failure(host.host).is_none());
        deployed.await.expect("the fold");
        assert_eq!(host.target(&folds, &committed), Some(running));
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

        let switched = systemd.switch(&target).await;
        switched.expect_err("no trial");
        assert_eq!(host.systemd.started(), [super::super::SWITCH_UNIT]);
        assert_eq!(host.statuses().await, [Status::new(running, Ok(()))]);
        assert_eq!(host.target(&folds, &committed), Some(target));
    }
}
