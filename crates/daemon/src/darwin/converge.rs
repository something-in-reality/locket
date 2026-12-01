//! [`Converge`]: a Mac moves itself to the system the newest `Declaration` names for it, which it
//! builds itself, and reports the system it runs.
//!
//! Each reconcile runs once the newest `Declaration` names this host, whose log then takes its
//! `Status`. It reads the system the Mac runs once no switch runs ([`running`]), so a
//! switch a process before this one started, which outlives it, is waited for, and appends the
//! `Status` of that system. It then reads the build the host moves to
//! ([`protocol::fold::Ref::next`]), which it builds itself: when there is one, it installs the
//! derivation's closure, builds the system through the Mac's nix daemon, and switches to it
//! ([`switch`]). A build or a switch that fails appends a
//! failed `Status` holding the error, which stands until the next `Declaration`. The process's
//! own job is among what an activation reloads: launchd then stops this process, the activation
//! runs on, and the process launchd starts next reports what it left.

use std::convert::Infallible;

use anyhow::Result;
use identity::{EndpointId, Host, Id, Name};
use log::{Log, Writer};
use nix::System;
use protocol::{Folds, Source, Status};
use tracing::{info, warn};

use super::switch::{running, switch};
use crate::install::{self, Installer};
use crate::tasks::backoff::{Backoff, Reconcile};
use crate::tasks::{daemon, report};

/// A Mac's converge task: this host, its cluster's name, which names the output of its switches,
/// its writer of `Status`, and how it installs and builds its system.
#[derive(Debug)]
pub(crate) struct Converge {
    host: Id<Host>,
    cluster: Name,
    writer: Writer<Status>,
    installer: Installer,
}

impl Converge {
    /// Returns the converge task of `host`, a darwin host of the cluster `cluster`, appending to
    /// `log` and installing with `installer`.
    pub(crate) fn new(host: Id<Host>, cluster: Name, log: &Log, installer: Installer) -> Self {
        Converge {
            host,
            cluster,
            writer: log.writer(),
            installer,
        }
    }

    /// Reconciles on `folds` ([`Backoff::run`]).
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(mut self, mut folds: Folds) -> Result<Infallible> {
        Backoff::default().run(&mut self, &mut folds).await
    }
}

impl Reconcile for Converge {
    const TASK: &'static str = "converge";

    /// Once the newest `Declaration` names this host: reports the system the Mac runs; then
    /// builds the build it moves to ([`protocol::fold::Ref::next`]), if any, and switches to it;
    /// and so on until none is due. A failed build or switch is reported, and no build is then due.
    ///
    /// A build ends, and the reconcile with it, once the newest `Declaration` names its system
    /// for no host (`Declaration::names`); a switch runs to its end.
    async fn reconcile(&mut self, folds: &mut Folds) -> Result<()> {
        let Some(declaration) = folds.borrow().declaration().cloned() else {
            return Ok(());
        };
        let host = self.host;
        if declaration.payload.topology().name(host).is_none() {
            return Ok(());
        }
        let providers: Vec<EndpointId> = install::providers(&declaration)
            .chain([declaration.author])
            .collect();
        loop {
            let running = running(&self.cluster).await?;
            let runs = Status::new(running.clone(), Ok(()));
            report(host, &mut self.writer, folds, &runs).await?;
            let next = folds.borrow().next(host, &running);
            let Some((_, Source::Build(build))) = next else {
                return Ok(());
            };
            let system = build.system();
            info!(%system, "building");
            let mut daemon = daemon().await?;
            let link = tempfile::tempdir()?;
            let out_link = link.path().join("system");
            let built = self
                .installer
                .build(&build, &providers, &mut daemon, &out_link);
            let built = tokio::select! {
                built = built => built?,
                () = folds.undeclared(&system) => {
                    info!(%system, "the newest declaration names the system for no host; leaving the build");
                    return Ok(());
                }
            };
            let switched = match built {
                Ok(system) => {
                    info!(%system, "switching");
                    self.switch(&system).await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = switched {
                warn!(%system, %error, "failed to switch");
                let failed = Status::new(system, Err(error));
                report(host, &mut self.writer, folds, &failed).await?;
            }
        }
    }
}

impl Converge {
    /// Switches the Mac to `system` ([`switch`]), and returns the failure the host's
    /// `Status` records: the switch's error, or the Mac running another system once it ended.
    async fn switch(&self, system: &System) -> Result<(), String> {
        let error = |error: anyhow::Error| format!("{error:#}");
        switch(&self.cluster, system).await.map_err(error)?;
        let running = System::from_link(System::CURRENT).map_err(|error| error.to_string())?;
        if running != *system {
            return Err(format!(
                "failed to switch to `{system}`: the Mac runs `{running}`"
            ));
        }
        Ok(())
    }
}
