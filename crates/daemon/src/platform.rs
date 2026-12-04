//! [`Platform`]: what a host's process does differently on NixOS under systemd
//! (`systemd::Systemd`) and on a Mac under launchd ([`crate::darwin::Launchd`]); and
//! [`Reporter`], through which a platform appends what it reports of the machine.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures_util::{Stream, stream};
use identity::{Host, Id};
use iroh::Endpoint;
use iroh::endpoint::Builder;
use iroh::protocol::RouterBuilder;
use log::{Log, Writer};
use nix::{Daemon, System};
use protocol::{Build, Folds, Relay, Stage, Status};
use tokio::signal::unix::{SignalKind, signal};

use crate::tasks::progress::Appender;
use crate::tasks::report;
use crate::tasks::supervisor::Supervisor;

/// The first wait after a failed reconcile, which doubles up to an hour.
const BACKOFF: Duration = Duration::from_secs(15);

/// The blob store, in the state directory ([`Platform::state`]).
pub(crate) const BLOBS: &str = "blobs";

/// The log's store, in the state directory.
pub(crate) const LOG: &str = "log";

/// ssh's server, in the state directory.
pub(crate) const SSH: &str = "ssh";

/// The gateway's certificates and ACME account, in the state directory.
pub(crate) const GATEWAY: &str = "gateway";

/// A builder's systems and jobs, in the state directory.
pub(crate) const BUILDER: &str = "builder";

/// The journal's forwarder's cursor, in the state directory of a NixOS host.
#[cfg(target_os = "linux")]
pub(crate) const JOURNAL_CURSOR: &str = "journal-cursor";

/// A switch's trial, in the state directory of a NixOS host.
#[cfg(target_os = "linux")]
pub(crate) const TRIAL: &str = "trial";

/// Why the host's process has not confirmed the trial, in the state directory of a NixOS host.
#[cfg(target_os = "linux")]
pub(crate) const UNCONFIRMED: &str = "unconfirmed";

/// What a host's process does differently on each platform: where its state directory is, how
/// it tells its service manager it serves, which diagnostics it forwards, what it reports of the
/// machine, and how it switches the machine to a system. What the process runs on is alike on
/// every platform unless one states otherwise: the endpoint it binds, the nix daemon that holds
/// the store, the signals its service manager stops and reloads it with, and the first wait after
/// a failed reconcile.
#[cfg_attr(
    not(any(test, feature = "test-utils")),
    expect(unreachable_pub, reason = "exported under `test-utils`")
)]
pub trait Platform: Send + Sync + 'static {
    /// Returns the process's state directory, whose entries are [`BLOBS`], [`LOG`], [`SSH`],
    /// [`GATEWAY`], [`BUILDER`], [`JOURNAL_CURSOR`], [`TRIAL`] and [`UNCONFIRMED`].
    fn state(&self) -> &Path;

    /// Tells the service manager the process serves.
    ///
    /// # Errors
    ///
    /// The service manager failing to take the notification.
    fn ready(&self) -> Result<()>;

    /// Spawns into `tasks` the platform's own tasks, as what forwards the process's diagnostics
    /// to `log`; by default none.
    fn tasks(&self, _tasks: &mut Supervisor, _log: &Log) {}

    /// Returns `router` accepting queries of the machine's journal on
    /// [`protocol::journal::ALPN`], where the platform has one; by default it has none, as a
    /// Mac's process logs to its user's file.
    fn journal(&self, router: RouterBuilder) -> RouterBuilder {
        router
    }

    /// Appends through `reporter` what the machine's boot and last switch left, once no switch
    /// runs: each failed switch, and the system the machine runs once it has committed it.
    /// Returns the system the machine has committed, which it moves on from.
    ///
    /// # Errors
    ///
    /// The machine failing to read, and an append failing.
    fn report(&self, reporter: &mut Reporter<'_>) -> impl Future<Output = Result<System>> + Send;

    /// Switches the machine to `system`, which the store holds, and returns once the switch has
    /// ended, reporting through `reporter`. Returns inside `Ok` the failure the machine's
    /// `Status` records, where the switch reports it itself, as a Mac's does; a NixOS host's
    /// switch records its own, which [`Platform::report`] appends. A NixOS host's process
    /// confirms here the trial of a switch under way, so a trial is confirmed by a reconcile that
    /// reached its switch.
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
    /// as why its process has not confirmed the switch's trial, which the switch's failure names.
    /// By default it takes nothing.
    fn failed(&self, _error: &anyhow::Error) {}

    /// Binds `bound`, one of the process's endpoints, on `relay`, its builder completed by
    /// `configure`, once for each attempt: the host's on the hosts' port ([`Relay::host`]), the
    /// log's on any.
    ///
    /// # Errors
    ///
    /// The endpoint failing to bind.
    fn bind(
        &self,
        bound: Bound,
        relay: Relay,
        configure: impl Fn(Builder) -> Builder + Send,
    ) -> impl Future<Output = Result<Endpoint>> + Send {
        async move {
            Ok(match bound {
                Bound::Host => relay.host(configure).await?,
                Bound::Log => configure(Endpoint::builder(relay)).bind().await?,
            })
        }
    }

    /// Returns the file the service manager loads the host's credential from at the process's
    /// start, which the process writes again on the relay a declaration states ([`relay`]); none
    /// where the credential derives from the machine's membership at each start, as on a Mac.
    ///
    /// [`relay`]: crate::relay
    fn credential(&self) -> Option<&Path> {
        None
    }

    /// Returns an identity of the machine that no disk of it holds, so a machine made again from
    /// a disk's snapshot has another; none by default.
    ///
    /// # Errors
    ///
    /// The identity failing to read.
    fn machine(&self) -> impl Future<Output = Result<Option<String>>> + Send {
        async { Ok(None) }
    }

    /// Returns the socket of the nix daemon that holds the machine's store, [`Daemon::SOCKET`].
    fn store(&self) -> &Path {
        Path::new(Daemon::SOCKET)
    }

    /// Returns the first wait after a failed reconcile, 15 s, which doubles up to an hour.
    fn backoff(&self) -> Duration {
        BACKOFF
    }

    /// Returns what ends once the service manager stops the process: its `SIGTERM`.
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

    /// Returns each reload the process takes: its `SIGHUP`, which a NixOS host's switch sends.
    ///
    /// # Errors
    ///
    /// The signal failing to be listened for.
    fn reloads(&self) -> Result<impl Stream<Item = ()> + Send + Unpin + 'static> {
        let hangups = signal(SignalKind::hangup()).context("failed to handle SIGHUP")?;
        let reloads = stream::unfold(hangups, |mut hangups| async move {
            hangups.recv().await.map(|()| ((), hangups))
        });
        Ok(Box::pin(reloads))
    }
}

/// An endpoint a host's process binds ([`Platform::bind`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, feature = "test-utils")),
    expect(unreachable_pub, reason = "exported under `test-utils`")
)]
pub enum Bound {
    /// The host's own, under its seed's key.
    Host,
    /// The log's, under the log's seed's key, on the log's host.
    Log,
}

/// What a platform appends a host's `Status` and `Progress` with, and the log it reads.
#[derive(Debug)]
#[cfg_attr(
    not(any(test, feature = "test-utils")),
    expect(unreachable_pub, reason = "exported under `test-utils`")
)]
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
    /// Appends `status` when the log is missing it, and returns once the status fold holds it
    /// ([`report`]).
    ///
    /// # Errors
    ///
    /// What [`report`] returns.
    #[cfg_attr(
        not(any(test, feature = "test-utils")),
        expect(unreachable_pub, reason = "exported under `test-utils`")
    )]
    pub async fn append(&mut self, status: &Status) -> Result<()> {
        report(self.host, self.writer, self.folds, status).await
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
