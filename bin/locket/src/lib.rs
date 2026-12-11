//! The `locket` command: the operator, with a person in front of it.
//!
//! [`run`] runs the command a person types, [`Arguments`], on a [`Machine`], and returns how it
//! ended. Everything outside the process is the machine's: its programs (`nix`, `nix-store`,
//! `sudo`), its directories and the key's file, the operator's kernel with the network and clock
//! it reaches, and the [`Terminal`]. [`Machine::this`] is the machine this process runs on.
//!
//! `status`, `logs` and `ssh` reach the locket this machine is a host of, by the host file its
//! system installs. Every other command of a locket runs among its files: in the working
//! directory or the nearest directory above it that holds them. `-C` names the files' directory,
//! and every command then reads them, so a machine that is no host, or a locket of a chain other
//! than this machine's, is reached by its files.

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use manifest::SecretFile;
use schema::Name;

mod cost;
mod darwin;
mod deploy;
mod files;
mod key;
mod line;
mod machine;
mod new;
mod nix;
mod operator;
mod plan;
mod release;
mod ssh;
mod step;
mod update;
mod watch;

pub use crate::deploy::Refusal;
pub use crate::machine::{Kernels, Machine, Terminal, Unset};
pub use crate::release::Release;
pub use crate::watch::Moment;

use crate::cost::cost;
use crate::deploy::{Consent, deploy};
use crate::line::{Line, Mark, counted};
use crate::operator::{Address, Operator, Within};
use crate::watch::{Query, Shown, status};

/// Run your machines and accounts
#[derive(Debug, Parser)]
#[command(
    name = "locket",
    version = identity::VERSION,
    arg_required_else_help = true,
    disable_help_subcommand = true
)]
pub struct Arguments {
    /// Run among the locket's files in DIR
    #[arg(short = 'C', value_name = "DIR", global = true)]
    pub directory: Option<PathBuf>,
    /// The command.
    #[command(subcommand)]
    pub verb: Verb,
}

/// The commands, in the order the help lists them.
#[derive(Debug, Subcommand)]
pub enum Verb {
    /// Deploy the locket
    Deploy {
        /// Locket to deploy [default: the only one]
        locket: Option<Name>,
        /// Make the changes as printed without asking
        #[arg(short, long)]
        yes: bool,
    },
    /// Show what would change
    Diff {
        /// Locket to compare [default: the only one]
        locket: Option<Name>,
    },
    /// Show hosts
    Status {
        /// Locket to show [default: the only one]
        locket: Option<Name>,
        /// Show the hosts again as records arrive, until interrupted
        #[arg(long)]
        watch: bool,
        /// Add each host's system beneath it
        #[arg(long)]
        long: bool,
    },
    /// Connect to a host
    Ssh {
        /// Host to connect to: [USER@][LOCKET/]HOST
        #[arg(value_name = "HOST")]
        target: String,
        /// Command to run [default: a login shell]
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Start a locket, a chain or an app
    #[command(args_conflicts_with_subcommands = true)]
    New {
        /// Name of the locket, or `chain`
        name: Option<Name>,
        /// What is started besides a locket.
        #[command(subcommand)]
        app: Option<NewApp>,
    },
    /// Seal a secret
    Seal {
        /// Path of the secret, ending in .secret
        path: SecretFile,
        /// Seal the file at OLD as PATH and remove OLD
        #[arg(long, value_name = "OLD")]
        from: Option<PathBuf>,
    },
    /// Print or restore the key as words, or write a host's credential
    #[command(subcommand_required = true)]
    Key {
        /// What is done with the key.
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Update pinned inputs
    Update {
        /// Inputs to update [default: all]
        input: Vec<String>,
    },
    /// Print the lines a host's components wrote to standard error
    Logs {
        /// Host whose lines to print: [LOCKET/]HOST
        host: HostRef,
        /// Component whose lines to print [default: every component]
        component: Option<Name>,
        /// Print lines from TIME on
        #[arg(long, value_name = "TIME")]
        since: Option<Moment>,
        /// Print lines up to TIME
        #[arg(long, value_name = "TIME")]
        until: Option<Moment>,
        /// Keep printing lines as the log takes them
        #[arg(short, long)]
        follow: bool,
    },
    /// Show what each account cost this month and last
    Cost {
        /// Locket whose accounts to show [default: the only one]
        locket: Option<Name>,
    },
}

/// What `locket new` starts besides a locket.
#[derive(Debug, Subcommand)]
pub enum NewApp {
    /// Start an app at ./NAME
    App {
        /// Name of the app
        name: Name,
    },
}

/// What `locket key` does.
#[derive(Debug, Subcommand)]
pub enum KeyAction {
    /// Print the key's 24 words at the terminal
    Export,
    /// Write the key from 24 words typed at the terminal
    Import,
    /// Write a host's credential to a new file, for a machine no provider makes
    Credential {
        /// The host: [LOCKET/]HOST
        host: HostRef,
        /// The file to write
        path: PathBuf,
    },
}

/// Runs the command `arguments` states on `machine`, writing what a person reads to its
/// terminal.
///
/// # Errors
///
/// Returns a [`Refusal`] where the command refuses before anything outside the locket changes,
/// and the errors of the key, the files, nix, the operator's kernel and the terminal.
pub async fn run(arguments: Arguments, machine: &Machine) -> anyhow::Result<Exit> {
    let within = Within::new(arguments.directory, &machine.working);
    let mut out = machine.terminal.out();
    let out = &mut *out;
    match arguments.verb {
        Verb::Deploy { locket, yes } => {
            let consent = if yes { Consent::Yes } else { Consent::Ask };
            deploy(machine, &within, locket.as_ref(), consent, out).await
        }
        Verb::Diff { locket } => {
            deploy(machine, &within, locket.as_ref(), Consent::Diff, out).await
        }
        Verb::Status {
            locket,
            watch,
            long,
        } => {
            let shown = Shown { long, watch };
            status(machine, &within, locket.as_ref(), shown, out).await
        }
        Verb::Logs {
            host,
            component,
            since,
            until,
            follow,
        } => {
            let query = Query {
                host: host.host,
                component,
                since,
                until,
                follow,
            };
            watch::logs(machine, &within, host.locket.as_ref(), &query, out).await
        }
        Verb::Ssh { target, command } => ssh::ssh(machine, &within, &target, &command).await,
        Verb::New { name, app: None } => new::locket(machine, &within, name).await,
        Verb::New {
            app: Some(NewApp::App { name }),
            ..
        } => new::app(machine, &name),
        Verb::Seal { path, from } => files::seal(machine, &within, &path, from.as_deref()).await,
        Verb::Key {
            action: KeyAction::Export,
        } => key::export(machine, out),
        Verb::Key {
            action: KeyAction::Import,
        } => key::import(machine).await,
        Verb::Key {
            action: KeyAction::Credential { host, path },
        } => key::credential(machine, &within, &host, &path).await,
        Verb::Update { input } => update::update(machine, &within, &input, out).await,
        Verb::Cost { locket } => cost(machine, &within, locket.as_ref(), out).await,
    }
}

/// A host as a command names it: `[LOCKET/]HOST`, its locket named where the directory is a
/// chain whose lockets state hosts of that name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRef {
    /// The locket; the one locket the directory states where `None`.
    pub locket: Option<Name>,
    /// The host.
    pub host: Name,
}

impl std::str::FromStr for HostRef {
    type Err = identity::Error;

    /// Parses `[LOCKET/]HOST`.
    fn from_str(text: &str) -> Result<HostRef, identity::Error> {
        Ok(match text.split_once('/') {
            Some((locket, host)) => HostRef {
                locket: Some(locket.parse()?),
                host: host.parse()?,
            },
            None => HostRef {
                locket: None,
                host: text.parse()?,
            },
        })
    }
}

impl fmt::Display for HostRef {
    /// Writes `[LOCKET/]HOST`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.locket {
            Some(locket) => write!(f, "{locket}/{}", self.host),
            None => write!(f, "{}", self.host),
        }
    }
}

/// How a command ends, as its exit code states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Every host runs the declaration; nothing failed.
    Converged,
    /// A refusal, a build, a switch or a change failed.
    Failed,
    /// The command line was refused.
    Usage,
    /// Hosts are still on their way.
    Unfinished,
    /// An interrupt ended the command; the hosts continue.
    Interrupted,
    /// A shell on a host ended with the remote command's exit status.
    Remote(u8),
}

impl From<Exit> for u8 {
    fn from(exit: Exit) -> u8 {
        match exit {
            Exit::Converged => 0,
            Exit::Failed => 1,
            Exit::Usage => 2,
            Exit::Unfinished => 75,
            Exit::Interrupted => 130,
            Exit::Remote(status) => status,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> ExitCode {
        ExitCode::from(u8::from(exit))
    }
}

impl From<&anyhow::Error> for Exit {
    /// Returns the exit of a command that failed with `error`: usage where it had no terminal to
    /// ask at, unfinished where the log does not answer, else failed.
    fn from(error: &anyhow::Error) -> Exit {
        match error.downcast_ref::<Refusal>() {
            Some(Refusal::Unasked) => Exit::Usage,
            Some(Refusal::Unreachable(_)) => Exit::Unfinished,
            _ => Exit::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::test::{CLOUD, LOCKET};

    use super::{Exit, HostRef};

    #[test]
    fn exit_codes_are_0_1_2_75_130() {
        let exits = [
            Exit::Converged,
            Exit::Failed,
            Exit::Usage,
            Exit::Unfinished,
            Exit::Interrupted,
        ];
        assert_eq!(exits.map(u8::from), [0, 1, 2, 75, 130]);
    }

    #[test]
    fn a_host_ref_is_an_optional_locket_and_a_host() {
        let named = HostRef {
            locket: Some(LOCKET),
            host: CLOUD,
        };
        let alone = HostRef {
            locket: None,
            host: CLOUD,
        };
        assert_eq!("test/cloud".parse::<HostRef>().ok(), Some(named));
        assert_eq!("cloud".parse::<HostRef>().ok(), Some(alone));
        assert_matches!(
            "Test/cloud".parse::<HostRef>(),
            Err(identity::Error::Value { .. })
        );
    }
}
