//! `locket-daemon`: a host's one locket process, a NixOS host's under systemd and a Mac's under
//! launchd, one program ([`serve`]) over each one's [`Platform`].
//!
//! The daemon joins the locket with the host's `Credential<Host>` and binds the host's endpoint
//! from it (`net`). On one router it serves admission's handshake, the blob store, ssh, OpenSSH's
//! `sshd -i` on each of its streams, and on a store host the log. An operator and a host reach
//! every protocol; a unit reaches the log and the blob store alone, and the handshake as any peer
//! does. The daemon admits by the newest
//! `Declaration`, folded from the log (`control::admission`).
//!
//! A store host holds a seat in the log: its own store of the log, served at the host's id, which
//! leads the log or replicates it (`log::server::Server::run`), and it keeps in its blob store
//! what its copy of the log names (`blob::Kept`). A daemon whose seat the newest `Declaration`
//! changes ends, to start again with it.
//!
//! The daemon runs its tasks under one [`Supervisor`], each with its restart policy as systemd's
//! `Restart=` states one: admission kept current, converge, the seat and what it keeps, the
//! relay's follower, and on NixOS the journal's forwarder and the check of what the host keeps.
//! Each task decides from the log's folds through `control`'s pure decisions. A task that fails
//! runs again after a backoff; the daemon runs until its service manager stops it, a task
//! without restart ends, or a fold ends, when it exits and the service manager starts it again.
//!
//! # Converge
//!
//! Every host moves itself to the system the newest `Declaration` names for it: it installs the
//! closure a builder's run built (`builder`), from the blob providers into nix's store, through the
//! host's blob store on a store host; switches to it; and appends a `Status`, with a `Progress`
//! for each stage. No host builds outside a job.
//!
//! # The switch
//!
//! | Host | Switches by |
//! |---|---|
//! | NixOS | `locket-daemon switch`, a transient systemd unit started through systemd's manager over D-Bus. It records its trial, activates as `switch-to-configuration test`, and commits the profile and boot entry once the daemon running the target has confirmed the trial, which its reconcile does at its own switch, reached as the next deploy reaches it; otherwise it reactivates the previous system and the host appends a failed `Status`, whose cause is why the daemon had not confirmed. systemd-boot's boot counting covers a system that fails at boot |
//! | Mac | nix-darwin's commands, setting the system profile and activating, with no trial, in a process group of their own |
//!
//! A system that drops or changes a filesystem of the running one is committed and booted into,
//! and one is refused while the persistent root holds an entry no path it keeps holds ([`Layout`]).
//!
//! # Secrets
//!
//! The opener places each secret a host's services and users read, and each unit's
//! `Credential<Unit>`, derived from the host's, at `units/<unit>` ([`secrets::open`]): on NixOS
//! `locket-daemon secrets`, which `locket-secrets.service` runs before every unit's service
//! starts; on a Mac the daemon itself at its start, before launchd starts a unit's daemon, which
//! waits for its credential.
//!
//! # Journal
//!
//! A NixOS host forwards its locket units' journal entries as `Diagnostic`s, each once, keeping
//! its cursor: the one way they reach the locket.
//!
//! # State
//!
//! | Path in the state directory | Written by | A function of |
//! |---|---|---|
//! | `log/` | the log's server, and converge before a store host's switch | nothing on the leader: it is the source; on a follower, the leader's store |
//! | `blobs/` | the blob store | the closures the folds name for the host |
//! | `ssh/` | ssh's server | the host's seed and its users |
//! | `journal-cursor` | the forwarder, on NixOS | the journal: the last entry the log took |
//! | `trial`, `unconfirmed` | the switch and the confirming daemon, on NixOS | a switch under way, and why the daemon has not confirmed it |
//!
//! The crate depends on neither `declaration` nor `build`: a running host reads no declaration.

mod config;
mod converge;
#[cfg(target_os = "macos")]
mod darwin;
mod kept;
mod layout;
mod platform;
mod progress;
mod relay;
mod seat;
pub mod secrets;
mod serve;
mod supervisor;
#[cfg(target_os = "linux")]
mod systemd;
#[cfg(feature = "test-utils")]
pub mod test_utils;
#[cfg(test)]
mod testing;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

pub use crate::config::Config;
pub use crate::layout::{Layout, Mount, Persistence};
pub use crate::platform::{Platform, Reporter, Settings};
pub use crate::serve::{EVENTS, serve};
pub use crate::supervisor::{Ended, Restart, Supervisor};

/// Returns the filter of the events the daemon logs: `RUST_LOG`, or without it [`EVENTS`].
pub(crate) fn filter() -> EnvFilter {
    EnvFilter::new(std::env::var("RUST_LOG").unwrap_or_else(|_| EVENTS.to_owned()))
}

/// `locket-daemon`'s command line: the daemon, as its service manager runs it, or one of the
/// commands NixOS runs of it.
#[derive(Debug, Parser)]
#[command(name = "locket-daemon", version, subcommand_negates_reqs = true)]
pub struct Cli {
    /// What a host's system states for its daemon, as TOML
    #[arg(long, required = true)]
    pub config: Option<PathBuf>,
    /// The link to the directory the daemon opens the configuration's secrets into
    #[cfg(target_os = "macos")]
    #[arg(long, required = true)]
    pub secrets: Option<PathBuf>,
    /// A command other than the daemon
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// What NixOS runs of `locket-daemon` besides the daemon.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Switch the host to a system, and back on failure
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Switch(systemd::switch::Switch),
    /// Serve one sshd on the standard streams, as a guest's vsock socket does
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Sshd,
    /// Open the host's secrets below their link
    #[command(hide = true)]
    Secrets {
        /// The secrets, as TOML: `locket.opened`
        #[arg(long)]
        config: PathBuf,
        /// The link to the directory the secrets are opened into
        #[arg(long)]
        secrets: PathBuf,
    },
}

impl Cli {
    /// Runs the daemon or the command, their events to the journal on NixOS and to standard error
    /// on a Mac.
    ///
    /// # Errors
    ///
    /// The subscriber failing to start, the configuration or the credential failing to read,
    /// and what the daemon or the command returns.
    #[cfg(target_os = "linux")]
    pub async fn run(self) -> Result<()> {
        systemd::subscriber()?;
        match self.command {
            None => {
                let config = self.config.expect("clap requires `--config`");
                let platform = systemd::Systemd::new()?;
                let credential = systemd::credential()?;
                let config = Config::read(&config)?;
                serve(platform, credential, &config, Settings::default()).await
            }
            Some(Command::Switch(switch)) => switch.run().await,
            Some(Command::Sshd) => match systemd::sshd()? {},
            Some(Command::Secrets { config, secrets }) => {
                let opened = secrets::read(&config)?;
                let credential = secrets::stores(systemd::credential()?, &opened);
                secrets::open(&opened, &credential, &secrets)
            }
        }
    }

    /// Runs the daemon or the command, their events to the journal on NixOS and to standard error
    /// on a Mac.
    ///
    /// # Errors
    ///
    /// The subscriber failing to start, the configuration or the credential failing to read,
    /// and what the daemon or the command returns.
    #[cfg(target_os = "macos")]
    pub async fn run(self) -> Result<()> {
        darwin::subscriber();
        let credential = darwin::credential()?;
        match self.command {
            None => {
                let config = Config::read(&self.config.expect("clap requires `--config`"))?;
                let secrets = self.secrets.expect("clap requires `--secrets`");
                serve(
                    darwin::Launchd::new(secrets),
                    credential,
                    &config,
                    Settings::default(),
                )
                .await
            }
            Some(Command::Secrets { config, secrets }) => {
                secrets::open(&secrets::read(&config)?, &credential, &secrets)
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::path::Path;

    use clap::error::ErrorKind;

    use super::*;

    fn parse(line: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("locket-daemon").chain(line.iter().copied()))
    }

    /// Returns the kind of the refusal of `line`.
    fn refused(line: &[&str]) -> ErrorKind {
        parse(line).map(drop).expect_err("a refused line").kind()
    }

    // The daemon takes its configuration alone on NixOS, where `locket-secrets.service` opens
    // the secrets; a command takes its own arguments.
    #[test]
    fn the_daemon_takes_its_configuration_and_a_command_its_own() {
        let cli = parse(&["--config", "/c"]).expect("the daemon");
        assert_eq!(cli.config.as_deref(), Some(Path::new("/c")));
        assert!(cli.command.is_none());
        assert_eq!(refused(&[]), ErrorKind::MissingRequiredArgument);
        assert_eq!(
            refused(&["--config", "/c", "--secrets", "/s"]),
            ErrorKind::UnknownArgument
        );

        let cli = parse(&["secrets", "--config", "/c", "--secrets", "/s"]).expect("secrets");
        let Some(Command::Secrets { config, secrets }) = cli.command else {
            panic!("expected secrets");
        };
        assert_eq!(
            (config.as_path(), secrets.as_path()),
            (Path::new("/c"), Path::new("/s"))
        );
        assert_eq!(
            refused(&["secrets", "--config", "/c"]),
            ErrorKind::MissingRequiredArgument
        );
        assert!(matches!(
            parse(&["sshd"]).expect("sshd").command,
            Some(Command::Sshd)
        ));
        assert_eq!(refused(&["sshd", "-i"]), ErrorKind::UnknownArgument);
    }
}
