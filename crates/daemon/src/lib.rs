//! `locket daemon`: a host's one locket process, a NixOS host's under systemd and a darwin
//! host's under launchd, one program over each one's platform.
//!
//! The daemon binds the host's endpoint and serves its protocols on one router: admission, whose
//! `protocol::admission::Admission` is also the endpoint's hook; ssh, OpenSSH's `sshd -i` on each
//! of its streams; and the blob store on the hosts whose roles name it. The log's host binds the
//! log's endpoint as well, under the key of the log's seed, and serves admission and the log there,
//! so the log is reached by its own id whichever host holds it; a host the newest `Declaration`
//! names for the log follows it into its own store until its leader hands it over (`seat`). On a
//! Mac it opens the host's secrets; on NixOS `locket-secrets.service` does. It runs its tasks
//! under one supervisor, each with its restart policy as systemd's `Restart=` states one:
//! converge on every host, the task that keeps the blob store's tags beside a blob store, the
//! record of the apps it runs, a runner of each app, the apps' keeper on a store host, the
//! builder and its build jobs on a builder, the gateway on the host its configuration makes one,
//! the seat on a host that holds the log, and on NixOS the journal's forwarder, the check of what
//! the host keeps and the credential's relay follower. Each task decides from the log's folds
//! through `protocol`'s pure decisions. A task that fails runs again after a backoff; the process
//! runs until its service manager stops it, a task without restart ends, or a fold ends, when it
//! exits and the service manager starts it again.
//!
//! [`Command`] is the command line `locket` hands the crate: `locket daemon` ([`Daemon`]); on
//! Linux the hidden `locket switch`, the transient unit a NixOS host's converge starts to switch
//! the host's system, the hidden `locket sshd`, the sshd a guest's vsock socket runs, and the
//! hidden `locket secrets`, which `locket-secrets.service` runs to open the host's secrets. On
//! Linux `Command::run` runs each; on a Mac the binary derives the host's credential from the root
//! seed and hands it to [`darwin::serve`]. The modules are `serve`, the process on any
//! platform; `platform`, what the process does differently on each: its state directory, its
//! notification of the service manager, its own tasks, what it reports of the machine and its
//! switch; `systemd`, NixOS's under systemd: the credential, the state directory, `sd_notify`,
//! systemd's manager over D-Bus,
//! the journal, NixOS's links, the trial and the switch; [`darwin`], a Mac's under launchd, and
//! its switch; `tasks`, converge, the builder, its jobs, the blob store's tags and the apps' tasks,
//! each a task the supervisor runs on the log's folds; and what those share: the closure
//! installer and the secrets.
//! The crate depends on neither `declaration`, `build` nor `provision`: a running host reads no
//! declaration.
//!
//! # Build jobs
//!
//! A builder takes the build jobs `locket build` submits for its own platform, one at a time, the
//! oldest first ([`protocol::job`]): it installs each derivation's `.drv` closure from the
//! store hosts and the submitter, builds it as it builds a host's system, and appends the
//! outcome with the build log and each output's closure as blobs, which it keeps for its newest
//! 16 finished jobs. A job withdrawn while it runs ends its build, and one whose `.drv` closure
//! no provider serves finishes failed. A builder restarted while it runs a job runs it again; a
//! host of a release before jobs leaves the `job` topic unread.
//!
//! # The switch
//!
//! | Host | Switches by |
//! |---|---|
//! | NixOS | `locket switch`, a transient systemd unit started through systemd's manager over D-Bus (`systemd::switch`, `systemd::manager`). It records its trial, activates as `switch-to-configuration test`, and commits the profile and boot entry once the process running the target has confirmed the trial, which its reconcile does at its own switch, reached as the next deploy reaches it (`systemd::platform`); otherwise it reactivates the previous system and the host appends a failed `Status`, whose cause is why the process had not confirmed. systemd-boot's boot counting covers a system that fails at boot |
//! | Mac | `darwin-rebuild`'s commands, with no trial, in a process group of their own holding the lock of their output ([`darwin`]) |
//!
//! # Apps
//!
//! `tasks::apps` holds the apps' runner, which hands an app its inputs' records, and the keeper,
//! which a store host runs to keep the blobs the apps' topics name.
//!
//! # State
//!
//! Each path a NixOS host's process writes, or has written for it, is a function of the log, of the host's
//! closure or of what the host runs, but for the journal's cursor and the trial with why it is
//! unconfirmed, facts about the machine that no record states; a Mac's are [`darwin`]'s:
//!
//! | Path | Written by | A function of |
//! |---|---|---|
//! | `log/` in the state directory | the log's server, and converge before a switch that gives the host the log's seed | nothing on the leader: it is the source; on a follower, the leader's store |
//! | `blobs/` | the blob store | the closures the folds name for the host |
//! | `builder/systems/<host>` | the builder | the hosts the newest `Declaration` assigns it |
//! | `builder/jobs/` | the builder's jobs | the job it runs: its build log and its outputs' links |
//! | `journal-cursor` | the forwarder | the journal: the last entry the log answered for |
//! | `ssh/` | ssh's server | the host's seed and the users it carries |
//! | `trial` | the switch and the confirming process | a switch under way |
//! | `unconfirmed` | the process, while it has not confirmed a trial | why: its last reconcile's failure |
//! | the opened secrets, below `/run/locket` | `locket-secrets.service`, at boot and at each switch that changes a secret | the closure's rekeyed secrets and the host's seed |
//! | the system profile and boot entries | the switch | the systems confirmed and committed |
//!
//! A host that loses its state directory loses only what it alone held: the forwarder sends its
//! boot's journal again, the builder links each system it builds for the next `Declaration`, and
//! a blob store fetches its closures again from the locket's other stores.
//!
//! # Journal
//!
//! `locket logs <host> [<unit>]` prints a NixOS host's journal without a shell on it: every
//! unit's entries, or one unit's as `journalctl --unit` selects them (`stalwart` is
//! `stalwart.service`), oldest first, one line each: time, unit, priority, message. `--since` and
//! `--until` bound the entries by time, each an RFC 3339 timestamp or a span before now such as
//! `1h`; `--follow` keeps printing each entry as the journal receives it. The host's process reads
//! journald for each query and keeps nothing; it answers the locket's hosts and the owner's
//! `locket`. A Mac's process has no journal to serve: its events are in its user's
//! `~/Library/Logs/locket.log`.
//!
//! The query is one request of [`protocol::journal`] answered by a stream of `Diagnostic`s, the
//! record a forwarded entry is, so nothing is stored twice. The forwarder and the query read the
//! journal one way (`systemd::journal`): matches, a start at the head, after a cursor or at a
//! time, an end time, and follow, on a thread of their own through libsystemd's sd-journal.

pub mod darwin;
mod install;
mod platform;
mod relay;
mod seat;
mod secrets;
mod serve;
#[cfg(target_os = "linux")]
mod systemd;
mod tasks;
#[cfg(target_os = "linux")]
mod trial;

use std::path::PathBuf;

#[cfg(target_os = "linux")]
use anyhow::Result;
use clap::Subcommand;

/// A host's process on a platform of a test's: [`serve`](test_utils::serve) over a
/// [`Platform`](test_utils::Platform), which reports through a [`Reporter`](test_utils::Reporter)
/// and spawns its own tasks into a [`Supervisor`](test_utils::Supervisor), and the events it logs
/// unless `RUST_LOG` names others, [`EVENTS`](test_utils::EVENTS).
///
/// The `test-utils` feature exports them, for tests of crates that run hosts in one process; a
/// build of a program leaves the feature off.
#[cfg(feature = "test-utils")]
pub mod test_utils {
    pub use crate::platform::{Bound, Platform, Reporter};
    pub use crate::serve::{EVENTS, serve};
    pub use crate::tasks::supervisor::{Restart, Supervisor, Task};
}

#[cfg(target_os = "linux")]
pub use crate::secrets::Secrets;
#[cfg(target_os = "linux")]
pub use crate::systemd::switch::Switch;

/// What a host's service manager runs: the daemon; on Linux the switch it starts, a guest's vsock
/// sshd, and the unit that opens the host's secrets.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run a host's process, as its service manager does
    #[command(hide = true)]
    Daemon(Daemon),
    /// Switch the host to a system, and back on failure
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Switch(Switch),
    /// Serve one sshd on the standard streams, as a guest's vsock socket does
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Sshd,
    /// Open the host's secrets below their link
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Secrets(Secrets),
}

/// `locket daemon`'s arguments: the process's configuration, and on a Mac the darwin host it is
/// and the link it opens the host's secrets below.
#[derive(Debug, clap::Args)]
pub struct Daemon {
    /// The darwin host this Mac is
    #[cfg(target_os = "macos")]
    pub host: identity::Name,
    /// The process's configuration, as TOML
    #[arg(long)]
    pub config: PathBuf,
    /// The link to the directory the secrets the host reads are opened into
    #[cfg(target_os = "macos")]
    #[arg(long)]
    pub secrets: PathBuf,
}

#[cfg(target_os = "linux")]
impl Command {
    /// Runs the daemon, the switch, sshd or the opening of the secrets, their events to the
    /// journal.
    ///
    /// # Errors
    ///
    /// The subscriber failing to start, the credential failing to read, and what the daemon, the
    /// switch, sshd or the opening of the secrets returns.
    pub async fn run(self) -> Result<()> {
        systemd::subscriber()?;
        match self {
            Command::Daemon(Daemon { config }) => {
                let platform = systemd::Systemd::new()?;
                let credential = systemd::credential()?;
                serve::serve(platform, credential, &config, None).await
            }
            Command::Switch(switch) => switch.run().await,
            Command::Sshd => match systemd::sshd()? {},
            Command::Secrets(secrets) => secrets.place(systemd::credential()?.seed()),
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
        Line::try_parse_from(std::iter::once("locket").chain(line.iter().copied()))
            .map(|line| line.command)
    }

    // On NixOS the daemon takes its configuration alone: `locket-secrets.service` opens the
    // secrets.
    #[test]
    fn daemon_takes_its_configuration() {
        let Ok(Command::Daemon(Daemon { config })) = parse(&["daemon", "--config", "/c"]) else {
            panic!("expected daemon");
        };
        assert_eq!(config, Path::new("/c"));
        assert!(parse(&["daemon"]).is_err());
        assert!(parse(&["daemon", "--config", "/c", "--secrets", "/s"]).is_err());
    }

    #[test]
    fn secrets_takes_its_paths() {
        let Ok(Command::Secrets(Secrets { config, secrets })) =
            parse(&["secrets", "--config", "/c", "--secrets", "/s"])
        else {
            panic!("expected secrets");
        };
        assert_eq!(config, Path::new("/c"));
        assert_eq!(secrets, Path::new("/s"));
        assert!(parse(&["secrets", "--config", "/c"]).is_err());
    }

    #[test]
    fn sshd_takes_nothing() {
        assert!(matches!(parse(&["sshd"]), Ok(Command::Sshd)));
        assert!(parse(&["sshd", "-i"]).is_err());
    }
}
