//! [`Platform`]: what a host's process does differently on NixOS under systemd
//! (`systemd::Systemd`) and on a Mac under launchd ([`crate::darwin::Launchd`]); and
//! [`Reporter`], through which a platform appends what it reports of the machine.

use std::convert::Infallible;
use std::path::Path;

use anyhow::Result;
use identity::{Host, Id};
use log::{Log, Writer};
use nix::System;
use protocol::{Folds, Status};
use tokio::task::JoinSet;

use crate::tasks::report;

/// What a host's process does differently on each platform: where its state directory is, how
/// it tells its service manager it serves, which diagnostics it forwards, what it reports of the
/// machine, and how it switches the machine to a system.
pub(crate) trait Platform: Send + 'static {
    /// Returns the process's state directory.
    fn state(&self) -> &Path;

    /// Tells the service manager the process serves.
    ///
    /// # Errors
    ///
    /// The service manager failing to take the notification.
    fn ready(&self) -> Result<()>;

    /// Spawns into `tasks` what forwards the process's diagnostics to `log`, waiting on `folds`
    /// after a refusal.
    fn diagnostics(&self, tasks: &mut JoinSet<Result<Infallible>>, log: &Log, folds: &Folds);

    /// Appends through `reporter` what the machine's boot and last switch left, once no switch
    /// runs: each failed switch, and the system the machine runs once it has committed it.
    /// Returns the system the machine has committed, which it moves on from.
    ///
    /// # Errors
    ///
    /// The machine failing to read, and an append failing.
    fn report(
        &mut self,
        reporter: &mut Reporter<'_>,
    ) -> impl Future<Output = Result<System>> + Send;

    /// Switches the machine to `system`, which the store holds, and returns once the switch has
    /// ended. Returns inside `Ok` the failure the machine's `Status` records, where the switch
    /// reports it itself, as a Mac's does; a NixOS host's switch records its own, which
    /// [`Platform::report`] appends.
    ///
    /// # Errors
    ///
    /// Any other failure, which fails the reconcile.
    fn switch(
        &mut self,
        system: &System,
    ) -> impl Future<Output = Result<Result<(), String>>> + Send;
}

/// What a platform appends a host's `Status` with, and the log it reads.
#[derive(Debug)]
pub(crate) struct Reporter<'a> {
    /// The host.
    pub(crate) host: Id<Host>,
    /// The host's writer of `Status`.
    pub(crate) writer: &'a mut Writer<Status>,
    /// The folds the `Status` is held by once appended.
    pub(crate) folds: &'a mut Folds,
    /// The log, which a NixOS host folds to confirm a switch.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "a Mac's switch has no trial to confirm")
    )]
    pub(crate) log: &'a Log,
}

impl Reporter<'_> {
    /// Appends `status` when the log is missing it, and returns once the status fold holds it
    /// ([`report`]).
    ///
    /// # Errors
    ///
    /// What [`report`] returns.
    pub(crate) async fn append(&mut self, status: &Status) -> Result<()> {
        report(self.host, self.writer, self.folds, status).await
    }
}
