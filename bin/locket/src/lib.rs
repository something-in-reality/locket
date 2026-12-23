//! The `locket` command: a caller of the `locketd` on its own machine.
//!
//! [`run`] runs what a person types, [`Arguments`], on a [`Machine`], and returns how it ended. The
//! command evaluates the locket's files with nix into a declaration, asks the hosts' controllers
//! what they would do with it and prints that, asks, and hands the declaration to this machine's
//! `locketd`. The rest is the hosts' work, which it shows from their events.
//!
//! Everything outside the process belongs to the machine: its programs, its directories, the locket's
//! key where it has it, its `locketd`, and the [`Terminal`]. [`Machine::this`] is the one that this
//! process runs on.
//!
//! A command that needs the locket's files reads them in the working directory, or in the nearest
//! directory above it that has a `locket.nix`. `-C` names another. The release of locket that the
//! files lock makes the declaration, as the hosts' systems are of that one: `bin/locket` of another
//! release runs that one's in its place ([`locked`]).

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use manifest::{SecretFile, SecretName};
use schema::Name;
use schema::kernel::Exit as Ended;

mod change;
mod deploy;
mod diff;
mod error;
mod files;
mod key;
mod line;
mod locketd;
mod log;
mod login;
mod machine;
mod new;
mod nix;
mod release;
mod story;

pub use crate::error::{Refusal, report};
pub use crate::machine::{Attached, Connection, Kernels, Machine, Terminal, Unset, Writer};
pub use crate::nix::locked;
pub use crate::release::Release;

/// Run a locket: its machines, its apps and what they need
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
    /// Show what this change would do
    Diff,
    /// Show it, ask, and deploy it
    Deploy {
        /// Deploy without asking
        #[arg(short, long)]
        yes: bool,
    },
    /// Show everything that happened, and why
    Log {
        /// Host to show alone
        host: Option<Name>,
        /// Show what happens as it does, until interrupted
        #[arg(short, long)]
        follow: bool,
    },
    /// Open a shell on a host, or run a program there, as yourself
    Run {
        /// Log in as root by the locket's key, to recover a host whose declaration is old or broken
        #[arg(long)]
        recover: bool,
        /// Host to log in to
        host: Name,
        /// Program to run there, with its arguments, joined by spaces into one line for your shell, as
        /// ssh does [default: the shell itself]
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        program: Vec<String>,
    },
    /// Encrypt a secret for the locket's hosts
    Seal {
        /// Path of the secret, ending in .secret
        path: SecretFile,
        /// Encrypt the secret at OLD again as PATH, then remove OLD
        #[arg(long, value_name = "OLD")]
        from: Option<PathBuf>,
    },
    /// Decrypt a secret to standard output
    Read {
        /// Path of the secret, ending in .secret
        path: SecretFile,
    },
    /// Export, import or derive from the locket's key
    #[command(subcommand_required = true)]
    Key {
        /// The key operation.
        #[command(subcommand)]
        action: KeyAction,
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
    /// Write a host's credential and first declaration, for a machine you install yourself
    Credential {
        /// The host
        host: Name,
        /// Directory to write them to
        #[arg(value_name = "DIRECTORY")]
        to: PathBuf,
    },
    /// Print a secret that the key derives for a host, of `locket.derivedSecrets`
    Secret {
        /// The host
        host: Name,
        /// Name of the secret
        name: SecretName,
    },
}

/// Runs the command given by `arguments` on `machine`, writing its output to the machine's terminal.
///
/// # Errors
///
/// Returns a [`Refusal`] if the command stops before anything changes, and an error if the files, nix,
/// the machine's `locketd` or the terminal fails.
pub async fn run(arguments: Arguments, machine: &Machine) -> anyhow::Result<Exit> {
    let within = arguments.directory.as_deref();
    match arguments.verb {
        Verb::Diff => diff::diff(machine, within).await,
        Verb::Deploy { yes } => deploy::deploy(machine, within, yes).await,
        Verb::Log { host, follow } => log::log(machine, host.as_ref(), follow).await,
        Verb::Run {
            recover,
            host,
            program,
        } => login::run(machine, within, &host, program, recover).await,
        Verb::Seal { path, from } => files::seal(machine, within, &path, from.as_deref()).await,
        Verb::Read { path } => files::print(machine, within, &path).await,
        Verb::Key { action } => match action {
            KeyAction::Export => key::export(machine),
            KeyAction::Import => key::import(machine).await,
            KeyAction::Credential { host, to } => {
                key::credential(machine, within, &host, &to).await
            }
            KeyAction::Secret { host, name } => key::secret(machine, within, &host, &name).await,
        },
        Verb::New { app: None, name } => new::locket(machine, within, name).await,
        Verb::New {
            app: Some(NewApp::App { name }),
            ..
        } => new::app(machine, within, &name).await,
    }
}

/// How a command ended, as reported by its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// It did what it says: after a deploy, every host runs the declaration.
    Converged,
    /// It was refused, or a build, a switch or another change failed.
    Failed,
    /// The command line was rejected.
    Usage,
    /// Some hosts do not run the declaration yet.
    Unfinished,
    /// An interrupt ended the command. The hosts continue.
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
    /// terminal to ask for confirmation, and [`Exit::Failed`] otherwise.
    fn from(error: &anyhow::Error) -> Exit {
        match error.downcast_ref::<Refusal>() {
            Some(Refusal::Unasked) => Exit::Usage,
            _ => Exit::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser as _};

    use super::{Arguments, Ended, Exit};

    #[test]
    fn the_directory_of_a_hosts_first_files_is_not_the_lockets() {
        let words = ["locket", "key", "credential", "vm", "out"];
        let arguments = Arguments::try_parse_from(words).expect("the arguments parse");
        assert_eq!(arguments.directory, None);
        Arguments::command().debug_assert();
    }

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
}
