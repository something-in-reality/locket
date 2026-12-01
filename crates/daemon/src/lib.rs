//! `belmont daemon`: a host's one belmont process, a NixOS host's under systemd and a darwin
//! host's under launchd ([`darwin`]).
//!
//! A NixOS host's daemon binds the host's one endpoint and serves its protocols on one router: admission,
//! whose `protocol::admission::Admission` is also the endpoint's hook; ssh, OpenSSH's `sshd -i` on
//! each of its streams; and the log and the blob store on the hosts whose roles name them. It runs
//! its tasks in one set: the journal's forwarder and converge on every host, the task that keeps
//! the blob store's tags beside a blob store, and the builder on a builder. Each task decides from
//! the log's folds through `protocol`'s pure decisions. The process runs until systemd stops it or
//! a task fails, when it exits and systemd restarts it.
//!
//! [`Command`] is the command line `belmont` hands the crate: `belmont daemon`; the hidden
//! `belmont switch`, the transient unit converge starts to switch the host's system; and the
//! hidden `belmont sshd`, the sshd a guest's vsock socket runs. Each runs on Linux alone; on
//! another platform [`Command`] has no variant, and the binary hands a Mac's process its identity
//! ([`darwin::serve`]). The modules are `serve`, which binds the endpoint, spawns the tasks and
//! runs that sshd; `systemd`, what binds the process to systemd and NixOS: the credential,
//! the state directory, `sd_notify`, the journal, NixOS's links and the switch; `tasks`,
//! converge, the builder and the blob store's tags, each a reconcile that one driver runs on the
//! log's folds; what those share: the closure installer, the trial and the secrets; and
//! `darwin`, a Mac's process, which reconciles on the same folds through the same driver and
//! installer. The crate depends on neither `declaration`, `build` nor `provision`: a running host
//! reads no declaration.
//!
//! # State
//!
//! Each path a NixOS host's process writes, or has written for it, is a function of the log, of the host's
//! closure or of what the host runs, but for the journal's cursor and the trial, facts about the
//! machine that no record states:
//!
//! | Path | Written by | A function of |
//! |---|---|---|
//! | `log/` in the state directory | the log's server | nothing: it is the source |
//! | `blobs/` | the blob store | the closures the folds name for the host |
//! | `builder/systems/<host>` | the builder | the hosts the newest `Declaration` assigns it |
//! | `journal-cursor` | the forwarder | the journal: the last entry the log answered for |
//! | `ssh/` | ssh's server | the host's seed and the users it carries |
//! | `trial` | converge, the switch and the confirming process | a switch under way |
//! | the opened secrets, below `/run/belmont-secrets` | the process, at its start | the closure's rekeyed secrets and the host's seed |
//! | the system profile and boot entries | the switch | the systems confirmed and committed |
//!
//! A host that loses its state directory loses only what it alone held: the forwarder sends its
//! boot's journal again, the builder links each system it builds for the next `Declaration`, and
//! a blob store fetches its closures again from the cluster's other stores.

pub mod darwin;
mod install;
#[cfg(target_os = "linux")]
mod secrets;
#[cfg(target_os = "linux")]
mod serve;
#[cfg(target_os = "linux")]
mod systemd;
mod tasks;
#[cfg(target_os = "linux")]
mod trial;

#[cfg(target_os = "linux")]
use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;

#[cfg(target_os = "linux")]
pub use crate::systemd::switch::Switch;

/// What systemd runs on a NixOS host: the daemon, the switch it starts, and a guest's vsock sshd.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// A NixOS host's process, which systemd runs
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Daemon {
        /// The process's configuration, as TOML
        #[arg(long)]
        config: PathBuf,
        /// The link to the directory the host's secrets are opened into, which each secret's
        /// destination links through
        #[arg(long)]
        secrets: PathBuf,
    },
    /// Switch the host to a system, and back on failure
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Switch(Switch),
    /// One sshd on the standard streams, as a guest's vsock socket runs it
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Sshd,
}

impl Command {
    /// Runs the daemon, the switch or sshd, their events to the journal.
    ///
    /// # Errors
    ///
    /// The subscriber failing to start, and what the daemon, the switch or sshd returns.
    pub async fn run(self) -> Result<()> {
        #[cfg(target_os = "linux")]
        systemd::subscriber()?;
        match self {
            #[cfg(target_os = "linux")]
            Command::Daemon { config, secrets } => serve::serve(&config, &secrets).await,
            #[cfg(target_os = "linux")]
            Command::Switch(switch) => switch.run().await,
            #[cfg(target_os = "linux")]
            Command::Sshd => match serve::sshd()? {},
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

    #[test]
    fn sshd_takes_nothing() {
        assert!(matches!(parse(&["sshd"]), Ok(Command::Sshd)));
        assert!(parse(&["sshd", "-i"]).is_err());
    }
}
