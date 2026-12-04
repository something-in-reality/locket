//! [`Converge`]: every host moves itself to the system the newest `Declaration` names for it, and
//! reports the system it runs; and [`Installer`], how it installs a closure.
//!
//! Each reconcile runs once the newest `Declaration` names this host, whose log then takes its
//! `Status`. The platform reports what the machine's boot and last switch left, once no switch
//! runs, and names the system the machine has committed ([`Platform::report`]). The reconcile
//! then reads the system the host moves to ([`control::fold::Ref::next`]): it installs the
//! closure a builder's run built and switches to it ([`Platform::switch`]), reporting each stage
//! and its counts as a `Progress`. A switch that fails appends a failed `Status`, which stands
//! until the next `Declaration` or the next run that builds its system.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use blob::Store;
use control::{Closure, Declaration, Folds, Source, Stage, Status};
use identity::{EndpointId, Host, Id};
use log::server::Server;
use log::{Log, Record, Writer};
use net::Endpoint;
use nix::{Daemon, StorePath};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::platform::{LOG, Platform, Reporter};
use crate::progress::Appender;
use crate::supervisor::changed;

/// The longest the nix daemon takes to accept a connection or answer a query.
const DAEMON: Duration = Duration::from_mins(1);

/// The longest an installation takes.
const INSTALL: Duration = Duration::from_hours(2);

/// What an installation reads from and writes to: the host's endpoint, its blob store, and the
/// socket of the nix daemon that holds its store.
#[derive(Debug, Clone)]
pub(crate) struct Installer {
    pub(crate) endpoint: Endpoint,
    pub(crate) store: Store,
    pub(crate) socket: PathBuf,
}

impl Installer {
    /// Connects to the nix daemon that holds the host's store.
    ///
    /// # Errors
    ///
    /// The connection failing, and outlasting [`DAEMON`].
    pub(crate) async fn daemon(&self) -> Result<Daemon> {
        let connected = tokio::time::timeout(DAEMON, Daemon::connect(&self.socket))
            .await
            .with_context(|| format!("timed out connecting to the nix daemon after {DAEMON:?}"))?;
        Ok(connected?)
    }

    /// Adds `closure`, whose root is `store_path`, to the store `daemon` holds, when it lacks the
    /// root ([`closure::install`]), calling `progress` with the bytes of the closure the store
    /// holds and its size. A store host (`stores`) installs through its blob store; any other
    /// host streams each NAR from `providers`.
    ///
    /// # Errors
    ///
    /// The daemon failing, every provider refusing, and the installation outlasting its bound.
    async fn install(
        &self,
        store_path: &StorePath,
        (closure, stores): (Closure, bool),
        providers: Vec<EndpointId>,
        daemon: &mut Daemon,
        progress: impl FnMut(u64, u64),
    ) -> Result<()> {
        let installed = async {
            if daemon.query_path_info(store_path).await?.is_some() {
                return Ok(());
            }
            let store = stores.then_some(&self.store);
            let installed =
                closure::install(closure, store, &self.endpoint, providers, daemon, progress);
            anyhow::Ok(installed.await?)
        };
        tokio::time::timeout(INSTALL, installed)
            .await
            .with_context(|| format!("timed out installing `{store_path}` after {INSTALL:?}"))?
            .with_context(|| format!("failed to install `{store_path}` from closure `{closure}`"))
    }
}

/// Returns the providers of the closures `declaration` names: the providers of blobs its
/// topology names, then its author, which serves each closure it names while it publishes.
pub(crate) fn providers(declaration: &Record<Declaration>) -> Vec<EndpointId> {
    let providers = declaration.payload.topology().providers().into_iter();
    providers.chain([declaration.author]).collect()
}

/// The converge task: this host, its writer of `Status`, its appender of `Progress`, the log, how
/// it installs, its platform, whether the daemon leads the log, and the daemon's reloads.
pub(crate) struct Converge<P> {
    pub(crate) host: Id<Host>,
    pub(crate) writer: Writer,
    pub(crate) progress: Appender,
    pub(crate) log: Log,
    pub(crate) installer: Installer,
    pub(crate) platform: Arc<P>,
    pub(crate) leads: watch::Receiver<bool>,
    pub(crate) reloads: watch::Receiver<()>,
    pub(crate) folds: Folds,
}

impl<P: Platform> Converge<P> {
    /// Reconciles and waits for the folds to change, or ends at a reload of the daemon, which a
    /// NixOS host's switch sends once it activated a system, committed it, or went back from it:
    /// a reload ends the reconcile under way, so a trial is confirmed while an installation is
    /// still running.
    ///
    /// # Errors
    ///
    /// The reconcile's failure, and the folds ending.
    pub(crate) async fn run(&mut self) -> Result<()> {
        self.reloads.mark_unchanged();
        let mut reloads = self.reloads.clone();
        tokio::select! {
            ran = async {
                self.reconcile().await?;
                Ok(changed(&mut self.folds).await?)
            } => ran,
            Ok(()) = reloads.changed() => {
                info!("reloaded");
                Ok(())
            }
        }
    }

    /// Converges ([`Converge::converge`]), and hands a failure to the platform
    /// ([`Platform::failed`]), which a NixOS host records for the switch under way.
    ///
    /// # Errors
    ///
    /// What [`Converge::converge`] returns.
    pub(crate) async fn reconcile(&mut self) -> Result<()> {
        let converged = self.converge().await;
        if let Err(error) = &converged {
            self.platform.failed(error);
        }
        converged
    }

    /// Returns the reporter of this host on its folds.
    fn reporter(&mut self) -> Reporter<'_> {
        Reporter {
            host: self.host,
            writer: &self.writer,
            folds: &mut self.folds,
            log: &self.log,
            progress: &self.progress,
        }
    }

    /// Once the newest `Declaration` names this host: reports what the machine left, and reads
    /// the system the host moves to from the one it has committed; then installs it and switches
    /// to it; and so on until none is due.
    ///
    /// An installation ends, and the reconcile with it, once the newest `Declaration`
    /// names its system for no host; a switch runs to its end. A store host's log store is created
    /// as a replica before the switch, so the system that carries the log's seed follows the log
    /// before it leads it.
    async fn converge(&mut self) -> Result<()> {
        let named = self.folds.borrow().declaration().is_some_and(|newest| {
            let topology = newest.payload.topology();
            topology.name(self.host).is_some()
        });
        if !named {
            return Ok(());
        }
        loop {
            let platform = Arc::clone(&self.platform);
            let committed = platform.report(&mut self.reporter()).await?;
            let leads = *self.leads.borrow();
            // The system, its source and the providers to fetch it from are one declaration's.
            let next = {
                let folds = self.folds.borrow();
                let newest = folds.declaration().cloned();
                folds.next(self.host, &committed, leads).zip(newest)
            };
            let Some(((system, source), declaration)) = next else {
                return Ok(());
            };
            let Source::Closure(closure) = source else {
                info!(%system, "no builder of the host's platform");
                return Ok(());
            };
            let stores = declaration.payload.topology().stores(self.host);
            let mut reports = self.progress.reports(self.host, declaration.offset);
            let mut daemon = self.installer.daemon().await?;
            reports.stage(Stage::Fetch);
            let installed = self.installer.install(
                system.store_path(),
                (closure, stores),
                providers(&declaration),
                &mut daemon,
                |held, total| reports.fetching(held, total),
            );
            tokio::select! {
                installed = installed => installed?,
                () = self.folds.undeclared(&system) => {
                    info!(%system, "newest declaration names no host for system");
                    return Ok(());
                }
            }
            if stores {
                Server::create_replica(platform.state().join(LOG))?;
            }
            info!(%system, "switching");
            reports.stage(Stage::Switch);
            if let Err(error) = platform.switch(&system, &mut self.reporter()).await? {
                warn!(%system, %error, "failed to switch");
                let failed = Status::new(system, Err(error));
                self.reporter().append(&failed).await?;
            }
        }
    }
}
