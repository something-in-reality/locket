//! `belmont daemon` on a Mac: [`Launchd`], a darwin host's platform, on which [`serve`] runs the
//! host's process under launchd as the Mac's primary user; and the Mac's switch.
//!
//! The process is a NixOS host's ([`crate::serve::serve`]) but for what the platform does: its
//! state directory is below its user's home, it notifies launchd of nothing and forwards no
//! diagnostics, and its converge builds the system the newest `Declaration` names for the host,
//! switches to it ([`switch`]), and appends the `Status` of the system the Mac runs once no
//! switch runs. The process's own job is among what an activation reloads: launchd then stops
//! this process, the activation runs on, and the process launchd starts next reports what it
//! left. Its sshd, run as this process's user, logs in that user alone.
//!
//! [`switch`] is the switch, which converge runs, and `belmont apply` on a Mac that has yet to
//! run its process; [`authorize`] has sudo ask for the password that first switch takes;
//! [`cache`] is the directory a switch's output is written in.
//!
//! # State
//!
//! Each path the process writes is below its user's home:
//!
//! | Path | Written by | A function of |
//! |---|---|---|
//! | `~/Library/Application Support/belmont/log/`, on a host named for the log | the log's server, and converge before a switch that gives the Mac the log's seed | nothing on the leader: it is the source; on a follower, the leader's store |
//! | `~/Library/Application Support/belmont/blobs/`, on an object host | the blob store | the closures the folds name for the host |
//! | `~/Library/Application Support/belmont/ssh/` | ssh's server | the host's seed and users |
//! | the opened secrets, below `~/Library/Application Support/belmont/secrets` | the process, at its start | the closure's rekeyed secrets and the host's seed |
//! | `~/Library/Caches/belmont/<cluster>/switch.log` | a switch | the last switch's output |
//! | the system profile | a switch | the system switched to |

mod switch;

use std::convert::Infallible;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use identity::{Credential, Name};
use log::Log;
use nix::System;
use protocol::{Folds, Status};
use tokio::task::JoinSet;
use uzers::os::unix::UserExt as _;

pub use self::switch::{authorize, switch};
use crate::platform::{Platform, Reporter};
use crate::serve;

/// The user's state directory of belmont, below the home, as macOS places an application's data.
const STATE: &str = "Library/Application Support/belmont";

/// The user's cache directory of belmont, below the home, as macOS places an application's
/// caches.
const CACHE: &str = "Library/Caches/belmont";

/// Returns the cache directory of the cluster `cluster` on this Mac, of this process's user:
/// `~/Library/Caches/belmont/<cluster>`, with the home resolved. It holds the output of the
/// Mac's switches, and what `belmont apply` keeps there.
///
/// # Errors
///
/// The current user not found.
pub fn cache(cluster: &Name) -> Result<PathBuf> {
    Ok(user()?.home_dir().join(CACHE).join(cluster.as_str()))
}

/// Runs the darwin host `credential` names, reading `config` and opening its secrets below the
/// link `secrets` ([`crate::serve::serve`]), until launchd stops the process or a task fails;
/// its events to standard error, which launchd writes to the user's log.
///
/// # Errors
///
/// The current user not found, and what [`crate::serve::serve`] returns.
pub async fn serve(credential: Credential, config: &Path, secrets: &Path) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(serve::filter())
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    let launchd = Launchd::new(credential.names().cluster.clone())?;
    serve::serve(launchd, credential, config, Some(secrets)).await
}

/// A Mac under launchd: its state directory, below its user's home, and its cluster, whose cache
/// directory holds its switch's output.
#[derive(Debug)]
pub(crate) struct Launchd {
    state: PathBuf,
    cluster: Name,
}

impl Launchd {
    /// Returns the Mac of the cluster `cluster`, its state directory below this process's user's
    /// home.
    ///
    /// # Errors
    ///
    /// The current user not found.
    fn new(cluster: Name) -> Result<Self> {
        let state = user()?.home_dir().join(STATE);
        Ok(Launchd { state, cluster })
    }
}

impl Platform for Launchd {
    fn state(&self) -> &Path {
        &self.state
    }

    /// Notifies nothing: launchd takes the process as started once it runs.
    fn ready(&self) -> Result<()> {
        Ok(())
    }

    /// Spawns nothing: the Mac's events reach its user's log alone.
    fn diagnostics(&self, _: &mut JoinSet<Result<Infallible>>, _: &Log, _: &Folds) {}

    /// Appends the `Status` of the system the Mac runs, read once no switch runs
    /// ([`switch::running`]), so a switch a process before this one started, which outlives it,
    /// is waited for; and returns that system.
    async fn report(&self, reporter: &mut Reporter<'_>) -> Result<System> {
        let running = switch::running(&self.cluster).await?;
        reporter
            .append(&Status::new(running.clone(), Ok(())))
            .await?;
        Ok(running)
    }

    /// Switches the Mac to `system` ([`switch`]), and returns inside `Ok` the failure the host's
    /// `Status` records: the switch's error, or the Mac running another system once it ended.
    async fn switch(&self, system: &System) -> Result<Result<(), String>> {
        if let Err(error) = switch(&self.cluster, system).await {
            return Ok(Err(format!("{error:#}")));
        }
        let running = System::from_link(System::CURRENT).map_err(|error| error.to_string());
        Ok(running.and_then(|running| {
            if running == *system {
                Ok(())
            } else {
                Err(format!(
                    "failed to switch to `{system}`: the Mac runs `{running}`"
                ))
            }
        }))
    }
}

/// Returns this process's user.
fn user() -> Result<uzers::User> {
    uzers::get_user_by_uid(uzers::get_current_uid()).context("current user not found")
}
