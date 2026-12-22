//! The `locket` command, the operator's interactive interface.
//!
//! [`run`] runs the command a person types, [`Arguments`], on a [`Machine`], and returns how it
//! ended. Everything outside the process belongs to the machine: its programs (`nix`,
//! `nix-store`), its directories and the key file, the operator's kernel with its network and
//! clock, and the [`Terminal`]. [`Machine::this`] returns the machine this process runs on.
//!
//! `status` and `logs` connect to the locket that this machine is a host of, using the
//! host file installed by its system. Every other command runs in a locket's files: in the
//! working directory, or the nearest ancestor directory that contains them. `-C` sets the files'
//! directory, and every command then reads those files. This is how to reach a locket from a
//! machine that is not a host, or a locket in a chain other than the one this machine belongs to.

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use manifest::{SecretFile, SecretName};
use schema::Name;
use schema::kernel::Exit as Ended;

mod action;
mod deploy;
mod diff;
mod error;
mod expect;
mod files;
mod key;
mod line;
mod login;
mod machine;
mod new;
mod nix;
mod observation;
mod operator;
mod plan;
mod release;
mod run;
mod simulated;
mod watch;

pub use crate::error::{Refusal, report};
pub use crate::machine::{
    Attached, Connection, Kernels, Local, Machine, OperatorKernel, Terminal, Unset, Writer,
};
pub use crate::release::Release;
pub use crate::simulated::Simulated;
pub use crate::watch::Moment;

use crate::deploy::{Consent, deploy};
use crate::diff::{Options, diff};
use crate::operator::{Address, Operator, Within};
use crate::watch::{Query, Shown, status};

/// Deploy and manage the machines of a locket
#[derive(Debug, Parser)]
#[command(
    name = "locket",
    version = identity::VERSION,
    arg_required_else_help = true,
    disable_help_subcommand = true
)]
pub struct Arguments {
    /// Run in DIR instead of the current directory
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
        /// Apply the changes without asking
        #[arg(short, long)]
        yes: bool,
    },
    /// Run a deploy in a simulation and show what it does
    Diff {
        /// Locket to compare [default: the only one]
        locket: Option<Name>,
        /// Fail unless the change does what FILE expects, one expectation a line: a text to appear,
        /// `never TEXT`, `and nothing else`, or `get URL is STATUS`
        #[arg(long, value_name = "FILE")]
        expect: Option<PathBuf>,
        /// Run from what the last diff observed, and contact no host and no vendor
        #[arg(long)]
        offline: bool,
    },
    /// Show the state of each host
    Status {
        /// Locket to show [default: the only one]
        locket: Option<Name>,
        /// Refresh as hosts report, until interrupted
        #[arg(long)]
        watch: bool,
        /// Show each host's system store path
        #[arg(long)]
        long: bool,
    },
    /// Open a shell on a host, or run a program there, as yourself
    Run {
        /// Log in as root by the locket's key, to recover a host whose declaration is old or broken
        #[arg(long)]
        recover: bool,
        /// Host to log in to
        host: Name,
        /// Program to run in your shell there, with its arguments [default: the shell itself]
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        program: Vec<String>,
    },
    /// Create a locket or an app
    #[command(args_conflicts_with_subcommands = true)]
    New {
        /// Name of the locket [default: the directory's name]
        name: Option<Name>,
        /// What is created instead of a locket.
        #[command(subcommand)]
        app: Option<NewApp>,
    },
    /// Encrypt a secret under the key
    Seal {
        /// Path of the secret, ending in .secret
        path: SecretFile,
        /// Re-encrypt the secret at OLD as PATH, then remove OLD
        #[arg(long, value_name = "OLD")]
        from: Option<PathBuf>,
    },
    /// Export, import or derive from the key
    #[command(subcommand_required = true)]
    Key {
        /// The key operation.
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Print the standard error of a host's components
    Logs {
        /// Host to read from: `[LOCKET/]HOST`
        host: HostRef,
        /// Component to read from [default: all]
        component: Option<Name>,
        /// Print lines since TIME, an RFC 3339 timestamp or a span such as 1h
        #[arg(long, value_name = "TIME")]
        since: Option<Moment>,
        /// Print lines until TIME, an RFC 3339 timestamp or a span such as 1h
        #[arg(long, value_name = "TIME")]
        until: Option<Moment>,
        /// Keep printing new lines as they arrive
        #[arg(short, long)]
        follow: bool,
    },
}

/// What `locket new` starts besides a locket.
#[derive(Debug, Subcommand)]
pub enum NewApp {
    /// Create an app in ./NAME
    App {
        /// Name of the app
        name: Name,
    },
}

/// What `locket key` does.
#[derive(Debug, Subcommand)]
pub enum KeyAction {
    /// Print the key as 24 words
    Export,
    /// Restore the key from its 24 words
    Import,
    /// Write a host's credential to a new file, for a machine you install yourself
    Credential {
        /// Host: `[LOCKET/]HOST`
        host: HostRef,
        /// File to write
        path: PathBuf,
    },
    /// Print a secret that the key derives for a host, of `locket.derivedSecrets`
    Secret {
        /// Host: `[LOCKET/]HOST` [default locket: the only one of the files]
        host: HostRef,
        /// Name of the secret
        name: SecretName,
    },
}

/// Runs the command given by `arguments` on `machine`, writing its output to the machine's
/// terminal.
///
/// # Errors
///
/// Returns a [`Refusal`] if the command is rejected before anything outside the locket changes,
/// and an error if the key, the files, nix, the operator's kernel or the terminal fails.
pub async fn run(arguments: Arguments, machine: &Machine) -> anyhow::Result<Exit> {
    let within = Within::new(arguments.directory, &machine.working);
    let mut out = machine.terminal.out();
    let out = &mut *out;
    match arguments.verb {
        Verb::Deploy { locket, yes } => {
            let consent = if yes { Consent::Yes } else { Consent::Ask };
            deploy(machine, &within, locket.as_ref(), consent, out).await
        }
        Verb::Diff {
            locket,
            expect,
            offline,
        } => {
            let options = Options { expect, offline };
            diff(machine, &within, locket.as_ref(), &options, out).await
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
        Verb::Run {
            recover,
            host,
            program,
        } => login::run(machine, &within, &host, program, recover).await,
        Verb::New { name, app: None } => new::locket(machine, &within, name).await,
        Verb::New {
            app: Some(NewApp::App { name }),
            ..
        } => new::app(machine, &within, &name).await,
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
        Verb::Key {
            action: KeyAction::Secret { host, name },
        } => key::secret(machine, &within, &host, &name, out).await,
    }
}

/// A host as named on the command line: `[LOCKET/]HOST`. The locket is needed where the files
/// declare several lockets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRef {
    /// The locket, or `None` for the only locket the directory declares.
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

/// How a command ended, as reported by its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Every host runs the declaration and nothing failed.
    Converged,
    /// The command was rejected, or a build, switch or change failed.
    Failed,
    /// The command line was rejected.
    Usage,
    /// Some hosts have not yet finished switching.
    Unfinished,
    /// An interrupt ended the command; the hosts continue.
    Interrupted,
    /// The program that `run` ran ended.
    Program(Ended),
}

impl From<Exit> for u8 {
    fn from(exit: Exit) -> u8 {
        match exit {
            Exit::Converged => 0,
            Exit::Failed => 1,
            Exit::Usage => 2,
            Exit::Unfinished => 75,
            Exit::Interrupted => 130,
            Exit::Program(Ended::Exited(status)) => status,
            // As a shell reports it.
            Exit::Program(Ended::Signaled(signal)) => signal.saturating_add(128),
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> ExitCode {
        ExitCode::from(u8::from(exit))
    }
}

impl From<&anyhow::Error> for Exit {
    /// Returns the exit of a command that failed with `error`: [`Exit::Usage`] if there was no
    /// terminal to ask for confirmation, [`Exit::Unfinished`] if the database did not respond, and
    /// [`Exit::Failed`] otherwise.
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

    use super::{Ended, Exit, HostRef};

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
    fn a_program_ends_the_command_as_a_shell_says_it_ended() {
        let ended = [Ended::Exited(7), Ended::Signaled(15)];
        let codes = ended.map(|ended| u8::from(Exit::Program(ended)));
        assert_eq!(codes, [7, 143]);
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
