//! The `locket` binary, which calls [`cli::run`] on this machine. An interrupt ends the command
//! with [`Exit::Interrupted`]. On failure, it prints [`cli::report`] of the error. Where the files
//! lock another release of locket, it becomes that one's ([`cli::locked`]).

use std::os::unix::process::CommandExt as _;
use std::process::ExitCode;

use anyhow::Context as _;
use clap::{CommandFactory as _, Parser as _};
use cli::{Arguments, Exit, Machine, Refusal};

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
        Err(mut error) => {
            if let Some(Refusal::Another(directory)) = error.downcast_ref() {
                let mut locked = cli::locked(directory, std::env::args_os().skip(1));
                error = error.context(locked.exec());
            }
            anstream::eprint!("{}", cli::report(&error));
            Exit::from(&error).into()
        }
    }
}
