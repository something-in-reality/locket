//! `belmont daemon` on a Mac: a darwin host's one belmont process, which the host's system runs
//! under launchd as its primary user, and the Mac's switch.
//!
//! [`serve`] binds the host's endpoint under the key its seed derives, and serves admission and
//! exec, whose sshd, run as this process's user, logs in that user alone. It writes the host's
//! secrets into its user's home (`secrets`), folds the log, and converges (`converge`): it builds
//! the system the newest `Declaration` names for the host, switches to it, and appends the
//! `Status` of the system the Mac runs. The host holds no role, so it serves neither the log nor
//! a blob store, and builds no system but its own.
//!
//! [`switch`] is the switch, which converge runs, and `belmont apply` on a Mac that has yet to
//! run its process; [`authorize`] has sudo ask for the password that first switch takes;
//! [`cache`] is the directory a switch's output is written in.
//!
//! # State
//!
//! Each path the process writes is below its user's home, in the directory of its cluster:
//!
//! | Path | Written by | A function of |
//! |---|---|---|
//! | `~/Library/Application Support/belmont/<cluster>/ssh/` | exec's server | the host's seed and the process's user |
//! | `~/Library/Application Support/belmont/<cluster>/secrets` | the process, at its start | the destinations of the secrets it wrote |
//! | each secret's destination | the process, at its start | the closure's rekeyed secrets and the host's seed |
//! | `~/Library/Caches/belmont/<cluster>/switch.log` | a switch | the last switch's output |
//! | the system profile | a switch | the system switched to |

mod converge;
mod secrets;
mod switch;

use std::convert::Infallible;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use identity::{Credential, Name};
use iroh::protocol::Router;
use log::Log;
use protocol::admission::{self, Admission};
use protocol::process::Process;
use protocol::{Declaration, Deploys, Relay, Statuses};
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, info};
use uzers::os::unix::UserExt as _;

pub use self::switch::{authorize, switch};
use crate::install::Installer;
use crate::tasks::{Folds, fold};

/// The user's state directory of belmont, below the home, as macOS places an application's data.
const STATE: &str = "Library/Application Support/belmont";

/// The manifest of the secrets written for a cluster, below its directory in [`STATE`].
const MANIFEST: &str = "secrets";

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

/// Runs the darwin host `credential` names until launchd stops the process or its converge
/// fails, then shuts the router down.
///
/// The process reads `config`, what its system states of the host
/// ([`protocol::process::Process`]), binds the host's endpoint on the relay `credential` holds,
/// or n0's, and on the hosts' port ([`Relay::host`]), with its [`Admission`] as the hook, and
/// serves on one router admission and exec,
/// whose sshd reads the files it writes below `ssh` in the cluster's directory of belmont's
/// state. It then writes the host's secrets, a failure of which it logs, folds the
/// `declaration`, `deploy` and `status` topics, hands the declaration fold to its admission, and
/// converges.
///
/// # Errors
///
/// `config` failing to read, the endpoint failing to bind, exec's files failing to write, and a
/// fold ending.
pub async fn serve(credential: &Credential, config: &Path) -> Result<()> {
    let process: Process = fs_err::read_to_string(config)?.parse().with_context(|| {
        format!(
            "failed to read the process configuration `{}`",
            config.display()
        )
    })?;
    let seed = credential.seed();
    let host = seed.id();
    let cluster = &credential.names().cluster;
    let user = user()?;
    let name: identity::UserName = user
        .name()
        .to_str()
        .context("invalid user name: not UTF-8")?
        .parse()?;
    let state = user.home_dir().join(STATE).join(cluster.as_str());
    let ssh = exec::Server::new(state.join("ssh"), &exec::Keys::from(seed), &[name])
        .context("failed to write the sshd files")?;
    let admission = Admission::new(credential.cluster());
    let endpoint = Relay::from(credential.relay().cloned())
        .host(|builder| {
            builder
                .secret_key(seed.endpoint_key())
                .hooks(admission.clone())
        })
        .await
        .context("failed to bind the host endpoint")?;
    let router = Router::builder(endpoint.clone())
        .accept(admission::ALPN, admission.clone())
        .accept(exec::ALPN, ssh)
        .spawn();
    info!(id = %endpoint.id(), "serving");
    let mut terminate = signal(SignalKind::terminate()).context("failed to handle SIGTERM")?;
    let tasks = async {
        if let Err(error) = secrets::write(&process.files, seed, &user, &state.join(MANIFEST)) {
            error!(error = %format_args!("{error:#}"), "failed to write the host's secrets");
        }
        let log = Log::new(endpoint.clone(), credential.log());
        let declarations = fold(&log, Declaration::newest).await?;
        admission.set_declarations(declarations.clone());
        let deploys = fold(&log, Deploys::insert).await?;
        let statuses = fold(&log, Statuses::insert).await?;
        let folds = Folds::new(declarations, deploys, statuses);
        let installer = Installer::new(endpoint.clone(), None);
        let converge = converge::Converge::new(host, cluster.clone(), &log, installer);
        converge.run(folds).await
    };
    let result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        ended = tasks => ended.map(|never: Infallible| match never {}),
    };
    router
        .shutdown()
        .await
        .context("failed to stop the router")?;
    result
}

/// Returns this process's user.
fn user() -> Result<uzers::User> {
    uzers::get_user_by_uid(uzers::get_current_uid()).context("current user not found")
}
