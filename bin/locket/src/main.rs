//! The `locket` binary, which calls [`cli::run`] on this machine. An interrupt ends the command
//! with [`Exit::Interrupted`], where the command is [interruptible](cli::Verb::interruptible). On
//! failure, it prints [`cli::report`] of the error.

use std::process::ExitCode;

use anyhow::Context as _;
use clap::{CommandFactory as _, Parser as _};
use cli::{Arguments, Exit, Machine};

fn main() -> ExitCode {
    // `COMPLETE=<shell> locket` prints the completion script for the shell; a shell that sources
    // it calls the command for each completion.
    clap_complete::CompleteEnv::with_factory(Arguments::command).complete();
    let arguments = Arguments::parse();
    let interruptible = arguments.verb.interruptible();
    let ran = tokio::runtime::Runtime::new()
        .context("failed to start the runtime")
        .and_then(|runtime| {
            let ran = runtime.block_on(async {
                let machine = Machine::this();
                tokio::select! {
                    exit = cli::run(arguments, &machine) => exit,
                    interrupted = tokio::signal::ctrl_c(), if interruptible => {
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
            anstream::eprint!("{}", cli::report(&error));
            Exit::from(&error).into()
        }
    }
}
