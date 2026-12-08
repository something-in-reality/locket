//! The `locket` command: an operator's kernel, with a person in front of it, and with
//! `locket kernel` a host's.
//!
//! An operator's commands run in a locket's directory, the current one or `--directory`. They
//! start a kernel of the locket's key that runs `deploy` and a `blob` of its own, send it
//! requests, and render the results. A failure prints `error:` and its chain on one line, and
//! exits non-zero.

use std::path::PathBuf;
use std::process::ExitCode;

use anstyle::{AnsiColor, Style};
use clap::{Args, Parser, Subcommand};
use identity::{Name, Report};

mod deploy;
mod follow;
mod host;
mod key;
mod new;
mod operator;
mod render;
mod seal;
mod status;

/// The style of the label `error:`.
const ERROR: Style = AnsiColor::Red.on_default().bold();

/// Runs your machines and accounts.
#[derive(Debug, Parser)]
#[command(name = "locket", version = identity::VERSION)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

/// A command.
#[derive(Debug, Subcommand)]
enum Command {
    /// Runs a host's kernel until a signal.
    Kernel {
        /// The host's credential.
        #[arg(long)]
        credential: PathBuf,
        /// The directory of each component's state.
        #[arg(long)]
        state: PathBuf,
        /// The directory of the newest declaration and the components loaded.
        #[arg(long)]
        cache: PathBuf,
    },
    /// Evaluates the locket's files, publishes the declaration, and follows each host to it.
    Deploy {
        #[command(flatten)]
        locket: Locket,
        /// Publishes without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Shows the changes `deploy` would publish, and changes nothing.
    Diff {
        #[command(flatten)]
        locket: Locket,
    },
    /// Shows what each host runs.
    Status {
        #[command(flatten)]
        locket: Locket,
    },
    /// Makes the key, or shows its words.
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
    /// Seals a component's secret into the locket's directory.
    Seal {
        #[command(flatten)]
        locket: Locket,
        /// The component, as `locket.toml` names it.
        component: Name,
        /// The secret, as the component's `secrets` name it.
        secret: Name,
    },
    /// Writes something new.
    New {
        #[command(subcommand)]
        command: NewCommand,
    },
}

/// The locket an operator's command is for.
#[derive(Debug, Args)]
struct Locket {
    /// The locket's directory.
    #[arg(long, default_value = ".")]
    directory: PathBuf,
}

/// A command of the key.
#[derive(Debug, Subcommand)]
enum KeyCommand {
    /// Makes a new key, where none is.
    New,
    /// Prints the key as 24 words, to a terminal.
    Words,
}

/// A command that writes something new.
#[derive(Debug, Subcommand)]
enum NewCommand {
    /// Writes a component's crate in a new directory of its name.
    Component {
        /// The component's name.
        name: Name,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Arguments::parse().command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            anstream::eprintln!("{ERROR}error:{ERROR:#} {}", Report::new(AsRef::<dyn std::error::Error>::as_ref(&error)));
            ExitCode::FAILURE
        }
    }
}

/// Runs `command`.
async fn run(command: Command) -> anyhow::Result<()> {
    match command {
        Command::Kernel {
            credential,
            state,
            cache,
        } => host::run(&credential, state, cache).await,
        Command::Deploy { locket, yes } => {
            let options = deploy::Options { diff: false, yes };
            deploy::run(&locket.directory, &options).await
        }
        Command::Diff { locket } => {
            let options = deploy::Options {
                diff: true,
                yes: false,
            };
            deploy::run(&locket.directory, &options).await
        }
        Command::Status { locket } => status::run(&locket.directory).await,
        Command::Key {
            command: KeyCommand::New,
        } => key::new(),
        Command::Key {
            command: KeyCommand::Words,
        } => key::words(),
        Command::Seal {
            locket,
            component,
            secret,
        } => seal::run(&locket.directory, &component, &secret),
        Command::New {
            command: NewCommand::Component { name },
        } => new::component(&name),
    }
}
