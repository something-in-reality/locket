//! [`Converge`]: every host moves itself to the system the newest `Declaration` names for it, and
//! reports the system it runs.
//!
//! Each reconcile runs once the newest `Declaration` names this host, whose log then takes its
//! `Status`. The platform reports what the machine's boot and last switch left, once no switch
//! runs, and names the system the machine has committed ([`Platform::report`]). The reconcile
//! then reads the system the host moves to from it ([`protocol::fold::Ref::next`]): when there is
//! one, it installs the system's closure, which the host's builder built, or builds the system
//! itself when the declaration assigns it no builder, as a Mac's; and switches to it
//! ([`Platform::switch`]), reporting each stage and its counts as a `Progress`
//! ([`Reports`](super::progress::Reports)). A build or a switch that fails appends a failed
//! `Status`, which stands until the next `Deploy` of its system, or for a system the host builds,
//! the next `Declaration`.

use std::sync::Arc;

use anyhow::Result;
use futures_util::StreamExt as _;
use futures_util::stream::BoxStream;
use identity::{EndpointId, Host, Id};
use log::server::Server;
use log::{Log, Writer};
use protocol::{Folds, Source, Stage, Status};
use tokio::sync::watch;
use tracing::{info, warn};

use super::progress::Appender;
use super::report;
use super::supervisor::{Restart, Task, changed};
use crate::install::{self, Installer};
use crate::platform::{Platform, Reporter};
use crate::seat::LOG;

/// The converge task: this host, its writer of `Status`, its appender of `Progress`, the log, how
/// it installs a closure and builds a system, its platform, whether the process leads the log,
/// and the process's reloads.
pub(crate) struct Converge<P> {
    host: Id<Host>,
    writer: Writer,
    progress: Appender,
    log: Log,
    installer: Installer,
    platform: Arc<P>,
    leads: watch::Receiver<bool>,
    /// Held apart from the task while a run borrows it whole.
    reloads: Option<BoxStream<'static, ()>>,
}

impl<P> std::fmt::Debug for Converge<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Converge")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl<P: Platform> Converge<P> {
    /// Returns the converge task of `host`, appending to `log` and its `Progress` to `progress`,
    /// installing with `installer`, reading and switching the machine through `platform`,
    /// keeping the system while `leads` holds that the process leads the log and the newest
    /// `Declaration` names another host for it ([`protocol::fold::Ref::next`]), and starting
    /// again on each of `reloads`.
    pub(crate) fn new(
        host: Id<Host>,
        log: &Log,
        progress: Appender,
        installer: Installer,
        platform: Arc<P>,
        leads: watch::Receiver<bool>,
        reloads: BoxStream<'static, ()>,
    ) -> Self {
        Converge {
            host,
            writer: log.writer(),
            progress,
            log: log.clone(),
            installer,
            platform,
            leads,
            reloads: Some(reloads),
        }
    }

    /// Converges ([`Converge::converge`]), and hands a failure to the platform
    /// ([`Platform::failed`]), which a NixOS host records for the switch under way.
    ///
    /// # Errors
    ///
    /// What [`Converge::converge`] returns.
    pub(crate) async fn reconcile(&mut self, folds: &mut Folds) -> Result<()> {
        let converged = self.converge(folds).await;
        if let Err(error) = &converged {
            self.platform.failed(error);
        }
        converged
    }
}

impl<P: Platform> Task for Converge<P> {
    const NAME: &'static str = "converge";
    const RESTART: Restart = Restart::Always;

    /// Reconciles on `folds` and waits for them to change, or ends at a reload of the process,
    /// which a NixOS host's switch sends once it activated a system, committed it, or went back
    /// from it: a reload ends the reconcile under way, so a trial is confirmed while an
    /// installation is still running.
    async fn run(&mut self, folds: &mut Folds) -> Result<()> {
        let mut reloads = self
            .reloads
            .take()
            .expect("the reloads are held between runs");
        let ran = tokio::select! {
            ran = async {
                self.reconcile(folds).await?;
                changed(folds).await?;
                Ok(())
            } => ran,
            Some(()) = reloads.next() => {
                info!("reloaded");
                Ok(())
            }
        };
        self.reloads = Some(reloads);
        ran
    }

    /// Returns at the next reload of the process, which ends the wait after a failed reconcile.
    async fn reload(&mut self) {
        let reloads = self
            .reloads
            .as_mut()
            .expect("the reloads are held between runs");
        if reloads.next().await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

impl<P: Platform> Converge<P> {
    /// Once the newest `Declaration` names this host: reports what the machine left, and reads
    /// the system the host moves to from the one it has committed; then installs or builds it,
    /// and switches to it; and so on until none is due.
    ///
    /// An installation or a build ends, and the reconcile with it, once the newest `Declaration`
    /// names its system for no host (`Declaration::names`); a switch runs to its end. The switch
    /// is where a NixOS host's process confirms the trial of a switch under way
    /// ([`Platform::switch`]), so a process confirms only once it has reached every call the
    /// reconcile makes before the switch.
    async fn converge(&mut self, folds: &mut Folds) -> Result<()> {
        let named = folds.borrow().declaration().is_some_and(|newest| {
            let topology = newest.payload.topology();
            topology.name(self.host).is_some()
        });
        if !named {
            return Ok(());
        }
        loop {
            let mut reporter = Reporter {
                host: self.host,
                writer: &self.writer,
                folds,
                log: &self.log,
                progress: &self.progress,
            };
            let committed = self.platform.report(&mut reporter).await?;
            let leads = *self.leads.borrow();
            // The system, its source and the providers to fetch it from are one declaration's.
            let next = {
                let folds = folds.borrow();
                let newest = folds.declaration().cloned();
                folds.next(self.host, &committed, leads).zip(newest)
            };
            let Some(((system, source), declaration)) = next else {
                return Ok(());
            };
            let mut reports = self.progress.reports(self.host, declaration.offset);
            let mut daemon = self.installer.daemon().await?;
            // The build's out-link, which roots the system until the switch.
            let link = tempfile::tempdir()?;
            let ready = async {
                match source {
                    Source::Closure(closure) => {
                        let providers = declaration.payload.topology().providers();
                        let providers = providers.into_iter().map(EndpointId::from).collect();
                        let installer = &self.installer;
                        let store_path = system.store_path();
                        reports.stage(Stage::Fetch);
                        let fetching = |held, total| reports.fetching(held, total);
                        installer
                            .install(store_path, closure, providers, &mut daemon, fetching)
                            .await?;
                        Ok(Ok(system.clone()))
                    }
                    Source::Build(build) => {
                        info!(%system, "building");
                        let providers = install::providers(&declaration);
                        let out_link = link.path().join("system");
                        reports.stage(Stage::Build);
                        let building = |builds| reports.building(builds);
                        let installer = &self.installer;
                        let built = installer.build(
                            &build.derivation,
                            build.closure,
                            &providers,
                            &mut daemon,
                            &out_link,
                            building,
                        );
                        built.await
                    }
                }
            };
            let ready = tokio::select! {
                ready = ready => ready?,
                () = folds.undeclared(&system) => {
                    info!(%system, "newest declaration names no host for system");
                    return Ok(());
                }
            };
            let switched = match ready {
                Ok(ready) => {
                    if folds.borrow().log() == Some(self.host) {
                        Server::create_replica(self.platform.state().join(LOG))?;
                    }
                    info!(system = %ready, "switching");
                    reports.stage(Stage::Switch);
                    let mut reporter = Reporter {
                        host: self.host,
                        writer: &self.writer,
                        folds,
                        log: &self.log,
                        progress: &self.progress,
                    };
                    self.platform.switch(&ready, &mut reporter).await?
                }
                Err(error) => Err(error),
            };
            if let Err(error) = switched {
                warn!(%system, %error, "failed to switch");
                let failed = Status::new(system, Err(error));
                report(self.host, &self.writer, folds, &failed).await?;
            }
        }
    }
}
