//! `belmont daemon`: a NixOS host's one belmont process, under systemd.
//!
//! The daemon binds the host's one endpoint and serves its protocols on one router: admission,
//! whose `protocol::admission::Admission` is also the endpoint's hook; exec, OpenSSH's `sshd -i` on
//! each of its streams; and the log and the blob store on the hosts whose roles name them. It runs
//! its tasks in one set: the journal's forwarder and converge on every host, the task that keeps
//! the blob store's tags beside a blob store, and the builder on a builder. Each task decides from
//! the log's folds through `protocol`'s pure decisions. The process runs until systemd stops it or
//! a task fails, when it exits and systemd restarts it.
//!
//! [`Command`] is the command line `belmont` hands the crate: `belmont daemon`, and the hidden
//! `belmont switch`, the transient unit converge starts to switch the host's system. Both run on
//! Linux alone; on another platform [`Command`] has no variant. The modules are `serve`, which
//! binds the endpoint and spawns the tasks; `systemd`, what binds the process to systemd and
//! NixOS: the credential, the state directory, `sd_notify`, the journal, NixOS's links and the
//! switch; `tasks`, converge, the builder and the blob store's tags, each reconciling on the
//! log's folds; and what those share: the closure installer, the backoff, the trial and the
//! secrets. The crate depends on neither `lock` nor `build`, which `deny.toml` holds: a running
//! host reads no declaration.

#[cfg(target_os = "linux")]
mod backoff;
#[cfg(target_os = "linux")]
mod install;
#[cfg(target_os = "linux")]
mod secrets;
#[cfg(target_os = "linux")]
mod serve;
#[cfg(target_os = "linux")]
mod systemd;
#[cfg(target_os = "linux")]
mod tasks;
#[cfg(target_os = "linux")]
mod trial;

#[cfg(target_os = "linux")]
use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;

#[cfg(target_os = "linux")]
pub use crate::systemd::switch::Switch;

/// What systemd runs on a NixOS host, and the switch the daemon starts.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// a NixOS host's process, which systemd runs
    #[cfg(target_os = "linux")]
    #[command(override_usage = "belmont daemon --config <path> --secrets <path>")]
    Daemon {
        /// The process's configuration, as TOML
        #[arg(long, value_name = "path")]
        config: PathBuf,
        /// The link to the directory the host's secrets are opened into, which each secret's
        /// destination links through
        #[arg(long, value_name = "path")]
        secrets: PathBuf,
    },
    /// switch the host to a system, and back on failure
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Switch(Switch),
}

impl Command {
    /// Runs the daemon or the switch, its events to the journal.
    ///
    /// # Errors
    ///
    /// The subscriber failing to start, and what the daemon or the switch returns.
    pub async fn run(self) -> Result<()> {
        match self {
            #[cfg(target_os = "linux")]
            Command::Daemon { config, secrets } => {
                systemd::subscriber()?;
                serve::serve(&config, &secrets).await
            }
            #[cfg(target_os = "linux")]
            Command::Switch(switch) => {
                systemd::subscriber()?;
                switch.run().await
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::path::Path;

    use clap::Parser;

    use super::*;

    /// A command line of [`Command`] alone.
    #[derive(Debug, Parser)]
    struct Line {
        #[command(subcommand)]
        command: Command,
    }

    fn parse(line: &[&str]) -> Result<Command, clap::Error> {
        Line::try_parse_from(std::iter::once("belmont").chain(line.iter().copied()))
            .map(|line| line.command)
    }

    #[test]
    fn daemon_takes_its_paths() {
        let Ok(Command::Daemon { config, secrets }) =
            parse(&["daemon", "--config", "/c", "--secrets", "/s"])
        else {
            panic!("expected daemon");
        };
        assert_eq!(config, Path::new("/c"));
        assert_eq!(secrets, Path::new("/s"));
        assert!(parse(&["daemon", "--config", "/c"]).is_err());
    }
}
