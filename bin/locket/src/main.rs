//! The `locket` binary, which calls [`cli::run`] on this machine. An interrupt ends the command
//! with [`Exit::Interrupted`]. On failure, it prints `error:` and the chain of causes on one line,
//! then a `help:` line if the error has a suggestion.

use std::process::ExitCode;

use anstyle::{AnsiColor, Style};
use anyhow::Context as _;
use clap::{CommandFactory as _, Parser as _};
use cli::{Arguments, Exit, Machine, Refusal};

/// The style of the label `error:`.
const ERROR: Style = AnsiColor::Red.on_default().bold();

/// The style of the label `help:`.
const HELP: Style = AnsiColor::Cyan.on_default().bold();

fn main() -> ExitCode {
    // `COMPLETE=<shell> locket` prints the completion script for the shell; a shell that sources
    // it calls the command for each completion.
    clap_complete::CompleteEnv::with_factory(Arguments::command).complete();
    let arguments = Arguments::parse();
    let ran = tokio::runtime::Runtime::new()
        .context("failed to start the runtime")
        .and_then(|runtime| {
            let ran = runtime.block_on(async {
                let machine = Machine::this();
                tokio::select! {
                    exit = cli::run(arguments, &machine) => exit,
                    interrupted = tokio::signal::ctrl_c() => {
                        interrupted.context("failed to listen for ctrl-c")?;
                        Ok(Exit::Interrupted)
                    }
                }
            });
            // Does not wait for a pending read of the terminal.
            runtime.shutdown_background();
            ran
        });
    match ran {
        Ok(exit) => exit.into(),
        Err(error) => {
            anstream::eprintln!("{ERROR}error:{ERROR:#} {error:#}");
            if let Some(help) = error.downcast_ref::<Refusal>().and_then(Refusal::help) {
                anstream::eprintln!("{HELP}help:{HELP:#} {help}");
            }
            Exit::from(&error).into()
        }
    }
}
