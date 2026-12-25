//! The `locket` command: a caller of the `locketd` on its own machine.
//!
//! It evaluates the locket's files with nix into a declaration and hands that to `locketd`; the
//! rest is the hosts' work, which it shows from their events. Everything outside the process
//! belongs to the [`Machine`]. The files are those of the nearest directory with a `locket.nix` or a
//! `chain/<name>.nix`, and the release that they lock runs in this one's place ([`locked`]).

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use manifest::SecretFile;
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
mod loss;
mod machine;
mod new;
mod nix;
mod story;

pub use crate::error::{Refusal, report};
pub use crate::machine::{Attached, Kernels, Machine, Terminal, Unset, Writer};
pub use crate::nix::locked;

use crate::files::Within;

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
    #[command(subcommand)]
    pub verb: Verb,
}

/// The commands, in the order the help lists them.
#[derive(Debug, Subcommand)]
pub enum Verb {
    /// Show what this change would do
    Diff {
        /// The locket [default: the directory's only one]
        locket: Option<Name>,
    },
    /// Show it, ask, and deploy it
    Deploy {
        /// The locket [default: the directory's only one]
        locket: Option<Name>,
        /// Deploy without asking, unless something would be lost that cannot be made again, as what
        /// is open on this host when it restarts
        #[arg(short, long)]
        yes: bool,
        /// Lose what cannot be made again of RESOURCE, as `locket diff` names it
        #[arg(long, value_name = "RESOURCE")]
        losing: Vec<String>,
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
        #[command(flatten)]
        of: Of,
        /// Host to log in to
        host: Name,
        /// Program to run there, with its arguments, joined by spaces into one line for your shell, as
        /// ssh does [default: the shell itself]
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        program: Vec<String>,
    },
    /// Encrypt a secret for the hosts that read it
    ///
    /// Without a path, encrypts again each secret that other hosts are to read than do, as a deploy does.
    /// A host opens what it reads already, so pull the newest files first.
    Seal {
        /// Path of the secret, ending in .secret
        path: Option<SecretFile>,
        /// Encrypt a new random password
        #[arg(long, requires = "path")]
        random: bool,
        #[command(flatten)]
        of: Of,
    },
    /// Decrypt a secret to standard output
    Read {
        /// Path of the secret, ending in .secret
        path: SecretFile,
        #[command(flatten)]
        of: Of,
    },
    /// Export, import or derive from the locket's key
    #[command(subcommand_required = true)]
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Create a locket, an app or a provider
    #[command(args_conflicts_with_subcommands = true)]
    New {
        /// Name of the locket [default: the directory's name]
        name: Option<Name>,
        #[command(subcommand)]
        project: Option<Project>,
    },
}

/// The locket that a command is for.
#[derive(Debug, Args)]
pub struct Of {
    /// The locket [default: the directory's only one]
    #[arg(long = "locket", value_name = "LOCKET")]
    pub locket: Option<Name>,
}

/// What `locket new` starts besides a locket.
#[derive(Debug, Subcommand)]
pub enum Project {
    /// Create an app in ./NAME
    App {
        /// Name of the app
        name: Name,
    },
    /// Create a provider of accounts in ./NAME
    Provider {
        /// Name of the provider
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
        #[command(flatten)]
        of: Of,
    },
    /// Print a password that a component derives, which needs no files
    ///
    /// That of a host's backups is `backup`, of `<HOST>/nixos` or `<HOST>/nix-darwin`.
    Secret {
        /// The locket
        locket: Name,
        /// The component on its host, as `vm/nixos`
        #[arg(value_name = "HOST/COMPONENT")]
        of: schema::Path,
        /// Name of the password
        name: String,
    },
}

/// Runs the command on `machine`, and returns how it ended.
pub async fn run(arguments: Arguments, machine: &Machine) -> anyhow::Result<Exit> {
    let directory = arguments.directory.as_deref();
    let within = |locket| Within { directory, locket };
    match arguments.verb {
        Verb::Diff { locket } => diff::diff(machine, within(locket)).await,
        Verb::Deploy {
            locket,
            yes,
            losing,
        } => deploy::deploy(machine, within(locket), yes, &losing).await,
        Verb::Log { host, follow } => log::log(machine, host.as_ref(), follow).await,
        Verb::Run {
            recover,
            of,
            host,
            program,
        } => login::run(machine, within(of.locket), &host, program, recover).await,
        Verb::Seal { path, random, of } => match path {
            Some(path) => files::seal(machine, within(of.locket), &path, random).await,
            None => files::seal_again(machine, within(of.locket)).await,
        },
        Verb::Read { path, of } => files::print(machine, within(of.locket), &path).await,
        Verb::Key { action } => match action {
            KeyAction::Export => key::export(machine),
            KeyAction::Import => key::import(machine).await,
            KeyAction::Credential { host, to, of } => {
                key::credential(machine, within(of.locket), &host, &to).await
            }
            KeyAction::Secret { locket, of, name } => key::secret(machine, &locket, &of, &name),
        },
        Verb::New {
            project: None,
            name,
        } => new::locket(machine, directory, name).await,
        Verb::New {
            project: Some(project),
            ..
        } => new::project(machine, directory, &project).await,
    }
}

/// How a command ended, as its exit code says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// After a deploy, every host runs the declaration.
    Converged,
    Failed,
    Usage,
    /// Some hosts do not run the declaration yet.
    Unfinished,
    /// The hosts go on.
    Interrupted,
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
