//! [`Platform`]: what a host's daemon does differently on NixOS under systemd and on a Mac under
//! launchd; [`Reporter`], through which a platform appends what it reports of the machine; and
//! [`Settings`], what the daemon runs on apart from its platform, which tests set.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use control::{Build, Folds, Stage, Status};
use identity::{Host, Id};
use log::{Batch, Log, Writer};
use nix::{Daemon, System};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tracing::info;

use crate::progress::Appender;
use crate::supervisor::{Supervisor, until};

/// The blob store, in the state directory ([`Platform::state`]).
pub(crate) const BLOBS: &str = "blobs";

/// The log's store, in the state directory.
pub(crate) const LOG: &str = "log";

/// ssh's server, in the state directory.
pub(crate) const SSH: &str = "ssh";

/// What a host's daemon runs on apart from its platform: the nix daemon's socket, the first wait
/// after a failed run of a task, and under `test-utils` the loopback network its endpoints bind
/// on. A test sets them; a host runs [`Settings::default`].
#[derive(Debug, Clone)]
pub struct Settings {
    /// The socket of the nix daemon that holds the machine's store, [`Daemon::SOCKET`].
    pub nix: PathBuf,
    /// The first wait after a failed run of a task, 15 s, which doubles up to an hour.
    pub backoff: Duration,
    /// The network every endpoint binds on, or `None` for the host's own.
    #[cfg(feature = "test-utils")]
    pub network: Option<net::Loopback>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            nix: PathBuf::from(Daemon::SOCKET),
            backoff: Duration::from_secs(15),
            #[cfg(feature = "test-utils")]
            network: None,
        }
    }
}

/// What a host's daemon does differently on each platform: where its state directory is, how it
/// tells its service manager it serves, what it runs of its own, what it reports of the machine, and how it switches the machine to a system. By default it is stopped by `SIGTERM`
/// and reloaded by `SIGHUP`, as both service managers do.
pub trait Platform: Send + Sync + 'static {
    /// Returns the daemon's state directory: the blob store at `blobs`, the log's store at `log`,
    /// ssh's files at `ssh`, and the platform's own entries.
    fn state(&self) -> &Path;

    /// Tells the service manager the daemon serves; by default nothing.
    ///
    /// # Errors
    ///
    /// The service manager failing to take the notification.
    fn ready(&self) -> Result<()> {
        Ok(())
    }

    /// Returns the link below which the daemon opens the secrets of its configuration at its
    /// start ([`crate::secrets::open`]), or `None` where another unit opens them, as NixOS's
    /// `locket-secrets.service` does; by default none.
    fn secrets(&self) -> Option<&Path> {
        None
    }

    /// Returns the file the service manager loads the host's credential from at the daemon's
    /// start, which the daemon writes again on the relay a declaration states; by default none.
    fn credential(&self) -> Option<&Path> {
        None
    }

    /// Returns an identity of the machine that no disk of it holds, so a machine made again from
    /// a disk's snapshot has another; by default none.
    ///
    /// # Errors
    ///
    /// The identity failing to read.
    fn machine(&self) -> impl Future<Output = Result<Option<String>>> + Send {
        async { Ok(None) }
    }

    /// Spawns into `tasks` the platform's own tasks, which append to `log` and read `folds`; by
    /// default none.
    fn spawn(&self, _tasks: &mut Supervisor, _log: &Log, _folds: &Folds) {}

    /// Appends through `reporter` what the machine's boot and last switch left, once no switch
    /// runs: each failed switch, and the system the machine runs once it has committed it.
    /// Returns the system the machine has committed, which it moves on from.
    ///
    /// # Errors
    ///
    /// The machine failing to read, and an append failing.
    fn report(&self, reporter: &mut Reporter<'_>) -> impl Future<Output = Result<System>> + Send;

    /// Switches the machine to `system`, which the store holds, and returns once the switch has
    /// ended. Returns inside `Ok` the failure the machine's `Status` records, where the switch
    /// reports it itself, as a Mac's does; a NixOS host's switch records its own, which
    /// [`Platform::report`] appends. A NixOS host's daemon confirms here the trial of a switch
    /// under way, so a trial is confirmed by a reconcile that reached its switch.
    ///
    /// # Errors
    ///
    /// Any other failure, which fails the reconcile.
    fn switch(
        &self,
        system: &System,
        reporter: &mut Reporter<'_>,
    ) -> impl Future<Output = Result<Result<(), String>>> + Send;

    /// Takes `error`, the failure of a reconcile, for a switch under way: a NixOS host records it
    /// as why its daemon has not confirmed the switch's trial, which the switch's failure names.
    /// By default it takes nothing.
    fn failed(&self, _error: &anyhow::Error) {}

    /// Returns what ends once the service manager stops the daemon: its `SIGTERM`.
    ///
    /// # Errors
    ///
    /// The signal failing to be listened for.
    fn stop(&self) -> Result<impl Future<Output = ()> + Send + 'static> {
        let mut terminate = signal(SignalKind::terminate()).context("failed to handle SIGTERM")?;
        Ok(async move {
            terminate.recv().await;
        })
    }

    /// Returns the daemon's reloads, each a change of the receiver: its `SIGHUP`, which a NixOS
    /// host's switch sends.
    ///
    /// # Errors
    ///
    /// The signal failing to be listened for.
    fn reloads(&self) -> Result<watch::Receiver<()>> {
        let mut hangups = signal(SignalKind::hangup()).context("failed to handle SIGHUP")?;
        let (reload, reloads) = watch::channel(());
        tokio::spawn(async move {
            while hangups.recv().await.is_some() {
                if reload.send(()).is_err() {
                    return;
                }
            }
        });
        Ok(reloads)
    }
}

/// What a platform appends a host's `Status` and `Progress` with, and the log it reads.
#[derive(Debug)]
pub struct Reporter<'a> {
    /// The host.
    pub(crate) host: Id<Host>,
    /// The host's writer of `Status`.
    pub(crate) writer: &'a Writer,
    /// The folds the `Status` is held by once appended.
    pub(crate) folds: &'a mut Folds,
    /// The log, which a NixOS host folds to confirm a switch.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "a Mac's switch has no trial to confirm")
    )]
    pub(crate) log: &'a Log,
    /// The host's appender of `Progress`.
    pub(crate) progress: &'a Appender,
}

impl Reporter<'_> {
    /// Appends `status` when the log is missing it ([`control::fold::Ref::missing`]), and returns
    /// once the status fold holds it.
    ///
    /// # Errors
    ///
    /// The log refusing or failing to answer the append, and the fold failing to hold it within
    /// [`log::ANSWER`].
    pub async fn append(&mut self, status: &Status) -> Result<()> {
        let host = self.host;
        if !self.folds.borrow().missing(host, status) {
            return Ok(());
        }
        let offset = self.writer.commit(Batch::new().put(status)).await?.start;
        info!(system = %status.system, result = ?status.result, %offset, "reported");
        until(self.folds, Some(log::ANSWER), |folds| {
            let newest = folds.statuses().get(host);
            newest.is_some_and(|newest| newest.offset >= offset)
        })
        .await
    }

    /// Reports that the host confirms its switch to `system`, as a `Progress` toward the newest
    /// `Declaration` when it names `system` for the host.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "a Mac's switch has no trial to confirm")
    )]
    pub(crate) fn confirming(&self, system: &System) {
        let folds = self.folds.borrow();
        let Some(newest) = folds.declaration() else {
            return;
        };
        let build = newest.payload.builds().get(&self.host);
        if build.map(Build::system).as_ref() == Some(system) {
            let mut reports = self.progress.reports(self.host, newest.offset);
            reports.stage(Stage::Confirm);
        }
    }
}
