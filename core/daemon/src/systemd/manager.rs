//! [`Manager`]: systemd's manager, `org.freedesktop.systemd1` on the system bus, through
//! `zbus_systemd`'s proxies of its D-Bus interface.
//!
//! It starts a transient service, as `systemd-run` does, and reloads or restarts a unit, as
//! `systemctl reload-or-restart` does, each waiting for the job systemd queues to be removed and
//! refusing one whose result is not `done`; and it reads a unit's [`ActiveState`], as
//! `systemctl is-active` does.

use anyhow::{Context as _, Result, bail};
use futures_util::StreamExt as _;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};
use zbus_systemd::systemd1::{ManagerProxy, UnitProxy};

/// A unit's `ActiveState`, as systemd's `org.freedesktop.systemd1.Unit` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum ActiveState {
    /// Started, bound, plugged in, as its type has it.
    Active,
    /// Active, and reloading its configuration.
    Reloading,
    /// Stopped, or never started: a unit systemd has not loaded is inactive.
    Inactive,
    /// Stopped after a failure.
    Failed,
    /// Starting.
    Activating,
    /// Stopping.
    Deactivating,
    /// Inactive while systemd cleans its resources.
    Maintenance,
    /// Active while systemd refreshes its extensions.
    Refreshing,
}

impl ActiveState {
    /// Returns whether the unit runs: whether systemd has started it and not yet stopped it.
    #[must_use]
    pub(crate) fn is_running(self) -> bool {
        !matches!(
            self,
            ActiveState::Inactive | ActiveState::Failed | ActiveState::Maintenance
        )
    }
}

/// systemd's manager over a D-Bus connection.
#[derive(Debug, Clone)]
pub(crate) struct Manager {
    connection: Connection,
}

impl Manager {
    /// Returns the manager on the system bus.
    ///
    /// # Errors
    ///
    /// The system bus failing to connect, and systemd refusing the subscription.
    pub(crate) async fn system() -> Result<Manager> {
        let connection = Connection::system()
            .await
            .context("failed to connect to the system bus")?;
        Manager::new(connection).await
    }

    /// Returns the manager answering on `connection`, subscribed to its signals, which systemd
    /// sends to subscribed clients alone. systemd takes one subscription of a connection and
    /// refuses the next, so the connection subscribes here, once.
    ///
    /// # Errors
    ///
    /// systemd refusing the subscription, and the connection failing.
    pub(crate) async fn new(connection: Connection) -> Result<Manager> {
        ManagerProxy::new(&connection)
            .await?
            .subscribe()
            .await
            .context("failed to subscribe to systemd's signals")?;
        Ok(Manager { connection })
    }

    /// Starts the transient service `unit` running `command` with `environment`, each
    /// `NAME=value`, ordered before each unit of `before`, as `systemd-run --service-type=exec
    /// --collect --property=Before=...` does, and returns once its start job is done. systemd holds
    /// one unit of the name, so a unit of it refuses the start.
    ///
    /// # Errors
    ///
    /// systemd refusing the unit, its start job failing, and the connection failing.
    pub(crate) async fn start(
        &self,
        unit: &str,
        command: Vec<String>,
        environment: Vec<String>,
        before: Vec<String>,
    ) -> Result<()> {
        let program = command.first().context("no program to run")?.clone();
        let properties = vec![
            property("Type", "exec")?,
            property("CollectMode", "inactive-or-failed")?,
            property("Environment", environment)?,
            property("Before", before)?,
            property("ExecStart", vec![(program, command, false)])?,
        ];
        let manager = self.proxy().await?;
        let started = manager.start_transient_unit(
            unit.to_owned(),
            "fail".to_owned(),
            properties,
            Vec::new(),
        );
        self.job(&manager, unit, started)
            .await
            .with_context(|| format!("failed to start `{unit}`"))
    }

    /// Reloads `unit`, or restarts it when it cannot reload, and starts it when it is stopped, as
    /// `systemctl reload-or-restart` does, and returns once its job is done.
    ///
    /// # Errors
    ///
    /// The job failing, and the connection failing.
    pub(crate) async fn reload_or_restart(&self, unit: &str) -> Result<()> {
        let manager = self.proxy().await?;
        let reloaded = manager.reload_or_restart_unit(unit.to_owned(), "replace".to_owned());
        self.job(&manager, unit, reloaded)
            .await
            .with_context(|| format!("failed to reload or restart `{unit}`"))
    }

    /// Returns `unit`'s active state; a unit systemd has not loaded is inactive.
    ///
    /// # Errors
    ///
    /// systemd reporting a state this build does not know, and the connection failing.
    pub(crate) async fn active_state(&self, unit: &str) -> Result<ActiveState> {
        let manager = self.proxy().await?;
        let path = manager.load_unit(unit.to_owned()).await?;
        let unit_proxy = UnitProxy::builder(&self.connection)
            .path(path)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        let state = unit_proxy.active_state().await?;
        state
            .parse()
            .with_context(|| format!("unknown active state `{state}` of `{unit}`"))
    }

    /// Returns the proxy of the manager's interface.
    async fn proxy(&self) -> Result<ManagerProxy<'_>> {
        Ok(ManagerProxy::new(&self.connection).await?)
    }

    /// Queues `unit`'s job by `queued` and waits for systemd to remove it.
    ///
    /// # Errors
    ///
    /// The job's result other than `done`, and the connection failing.
    async fn job(
        &self,
        manager: &ManagerProxy<'_>,
        unit: &str,
        queued: impl Future<Output = zbus::Result<OwnedObjectPath>>,
    ) -> Result<()> {
        let mut removed = manager.receive_job_removed().await?;
        let job = queued.await?;
        while let Some(signal) = removed.next().await {
            let args = signal.args()?;
            if *args.job() != job {
                continue;
            }
            return match args.result().as_str() {
                "done" => Ok(()),
                result => bail!("job of `{unit}` ended `{result}`"),
            };
        }
        bail!("the system bus closed before the job of `{unit}` ended")
    }
}

/// Returns the unit property `name` of `value`.
///
/// # Errors
///
/// A value carrying a file descriptor, which no property here does.
fn property<'a>(
    name: &str,
    value: impl Into<Variant<'a>> + zbus::DynamicType,
) -> Result<(String, OwnedVariant)> {
    let value = OwnedVariant::try_from(Variant::new(value))?;
    Ok((name.to_owned(), value))
}

#[cfg(test)]
pub(crate) mod fake {
    //! A systemd manager answering over a peer-to-peer connection in process, as systemd answers
    //! one connection: it takes one subscription and refuses the next, sends its signals to a
    //! subscribed client alone, serves each unit at a path of its own, runs each transient unit
    //! started until the test ends it and refuses to start a unit that runs, and removes each job
    //! `done` at once, each job at a path of its own. A test may have it refuse every later call.

    use std::collections::BTreeSet;
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use zbus::object_server::{ObjectServer, SignalEmitter};
    use zbus::{Guid, OwnedObjectPath, OwnedVariant, connection, interface};

    use super::Manager;

    /// What the fake holds: whether its client has subscribed, the units that run, the transient
    /// units started, by name, the jobs queued, and whether it refuses every call.
    #[derive(Debug, Default)]
    struct State {
        subscribed: bool,
        running: BTreeSet<String>,
        started: Vec<String>,
        jobs: u32,
        refusing: bool,
    }

    /// The fake's state, shared by its interfaces and the test.
    type Shared = Arc<Mutex<State>>;

    fn lock(state: &Shared) -> MutexGuard<'_, State> {
        state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the error of a call the fake refuses, after the test had it refuse every call.
    fn refused() -> zbus::fdo::Error {
        zbus::fdo::Error::Failed("refused".to_owned())
    }

    /// The fake's manager interface.
    struct Systemd(Shared);

    #[interface(name = "org.freedesktop.systemd1.Manager")]
    impl Systemd {
        async fn subscribe(&self) -> zbus::fdo::Result<()> {
            let mut state = lock(&self.0);
            if state.refusing {
                return Err(refused());
            }
            if state.subscribed {
                let refused = "Client is already subscribed.".to_owned();
                return Err(zbus::fdo::Error::Failed(refused));
            }
            state.subscribed = true;
            Ok(())
        }

        /// Returns `name`'s path, serving the unit there.
        async fn load_unit(
            &self,
            name: String,
            #[zbus(object_server)] server: &ObjectServer,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            if lock(&self.0).refusing {
                return Err(refused());
            }
            let path = unit_path(&name);
            let unit = Unit {
                name,
                state: Arc::clone(&self.0),
            };
            server.at(&path, unit).await?;
            Ok(path)
        }

        async fn start_transient_unit(
            &self,
            name: String,
            _mode: String,
            _properties: Vec<(String, OwnedVariant)>,
            _aux: Vec<(String, Vec<(String, OwnedVariant)>)>,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            {
                let mut state = lock(&self.0);
                if state.refusing {
                    return Err(refused());
                }
                if !state.running.insert(name.clone()) {
                    let exists = format!("Unit {name} was already loaded or has a fragment file.");
                    return Err(zbus::fdo::Error::Failed(exists));
                }
                state.started.push(name.clone());
            }
            self.done(&emitter, name).await
        }

        async fn reload_or_restart_unit(
            &self,
            name: String,
            _mode: String,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            if lock(&self.0).refusing {
                return Err(refused());
            }
            self.done(&emitter, name).await
        }

        #[zbus(signal)]
        async fn job_removed(
            emitter: &SignalEmitter<'_>,
            id: u32,
            job: OwnedObjectPath,
            unit: String,
            result: String,
        ) -> zbus::Result<()>;
    }

    impl Systemd {
        /// Queues a job of `unit`, emits its removal as `done` when the client has subscribed, and
        /// returns the job.
        async fn done(
            &self,
            emitter: &SignalEmitter<'_>,
            unit: String,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            let (id, subscribed) = {
                let mut state = lock(&self.0);
                state.jobs += 1;
                (state.jobs, state.subscribed)
            };
            let job = format!("/org/freedesktop/systemd1/job/{id}");
            let job = OwnedObjectPath::try_from(job).expect("a path");
            if subscribed {
                Systemd::job_removed(emitter, id, job.clone(), unit, "done".to_owned()).await?;
            }
            Ok(job)
        }
    }

    /// Returns the path of the unit `name`, each byte but an ASCII letter or digit escaped as
    /// `_xx`, as systemd escapes it.
    fn unit_path(name: &str) -> OwnedObjectPath {
        let escaped: String = name
            .bytes()
            .map(|byte| {
                if byte.is_ascii_alphanumeric() {
                    char::from(byte).to_string()
                } else {
                    format!("_{byte:02x}")
                }
            })
            .collect();
        let path = format!("/org/freedesktop/systemd1/unit/{escaped}");
        OwnedObjectPath::try_from(path).expect("a path")
    }

    /// The fake's unit interface of one unit: active while it runs, inactive otherwise.
    struct Unit {
        name: String,
        state: Shared,
    }

    #[interface(name = "org.freedesktop.systemd1.Unit")]
    impl Unit {
        #[zbus(property)]
        async fn active_state(&self) -> zbus::fdo::Result<String> {
            let state = lock(&self.state);
            if state.refusing {
                return Err(refused());
            }
            let running = state.running.contains(&self.name);
            Ok(if running { "active" } else { "inactive" }.to_owned())
        }
    }

    /// The fake systemd: its connection, and its state.
    #[derive(Debug)]
    pub(crate) struct Fake {
        _connection: zbus::Connection,
        state: Shared,
    }

    impl Fake {
        /// Returns the names of the transient units started, in order.
        pub(crate) fn started(&self) -> Vec<String> {
            lock(&self.state).started.clone()
        }

        /// Runs `unit`, as a unit started before the client connected runs.
        pub(crate) fn run(&self, unit: &str) {
            lock(&self.state).running.insert(unit.to_owned());
        }

        /// Ends `unit`, which systemd then reports inactive.
        pub(crate) fn end(&self, unit: &str) {
            lock(&self.state).running.remove(unit);
        }

        /// Refuses every later call, as a systemd that no longer answers the connection.
        pub(crate) fn refuse(&self) {
            lock(&self.state).refusing = true;
        }
    }

    /// Returns a fake systemd and the manager connected to it.
    pub(crate) async fn manager() -> (Fake, Manager) {
        let (server, client) = UnixStream::pair().expect("a socket pair");
        let state = Shared::default();
        let server = connection::Builder::unix_stream(server)
            .server(Guid::generate())
            .p2p()
            .serve_at("/org/freedesktop/systemd1", Systemd(Arc::clone(&state)))
            .build();
        let client = connection::Builder::unix_stream(client).p2p().build();
        let (server, client) = tokio::try_join!(server, client).expect("a connection");
        let fake = Fake {
            _connection: server,
            state,
        };
        let manager = Manager::new(client).await.expect("the subscription");
        (fake, manager)
    }

    // The manager starts a unit and reloads one, each once its job is removed, and reads a
    // unit's state: running once started, until it ends.
    #[tokio::test]
    async fn manager_waits_for_each_job_and_reads_a_units_state() {
        let (fake, manager) = manager().await;
        let command = vec!["/bin/true".to_owned()];
        manager
            .start(
                "locket-switch.service",
                command,
                vec!["PATH=/bin".to_owned()],
                vec!["locket.service".to_owned()],
            )
            .await
            .expect("the start");
        assert_eq!(fake.started(), ["locket-switch.service"]);
        manager
            .reload_or_restart("locket.service")
            .await
            .expect("the reload");
        let state = manager.active_state("locket-switch.service").await;
        assert_eq!(state.expect("the state"), super::ActiveState::Active);
        fake.end("locket-switch.service");
        let state = manager.active_state("locket-switch.service").await;
        assert_eq!(state.expect("the state"), super::ActiveState::Inactive);
        assert!(!super::ActiveState::Inactive.is_running());
        assert!(super::ActiveState::Activating.is_running());
        assert_eq!("reloading".parse(), Ok(super::ActiveState::Reloading));
    }
}
