//! `locket`: [`locket_cli::run`] on this machine. An interrupt ends the command
//! [`Exit::Interrupted`]; a failure prints `error:` and its chain on one line.

use std::process::ExitCode;

use anstyle::{AnsiColor, Style};
use anyhow::Context as _;
use clap::{CommandFactory as _, Parser as _};
use locket_cli::{Arguments, Exit, Machine};

/// The style of the label `error:`.
const ERROR: Style = AnsiColor::Red.on_default().bold();

fn main() -> ExitCode {
    // `COMPLETE=<shell> locket` prints the shell's completion script; a shell that sources it
    // asks the command for each completion.
    clap_complete::CompleteEnv::with_factory(Arguments::command).complete();
    let arguments = Arguments::parse();
    let ran = tokio::runtime::Runtime::new()
        .context("failed to start the runtime")
        .and_then(|runtime| {
            let ran = runtime.block_on(async {
                let machine = Machine::this()?;
                tokio::select! {
                    exit = locket_cli::run(arguments, &machine) => exit,
                    interrupted = tokio::signal::ctrl_c() => {
                        interrupted.context("failed to watch for an interrupt")?;
                        Ok(Exit::Interrupted)
                    }
                }
            });
            // A read of the terminal in flight is not waited for.
            runtime.shutdown_background();
            ran
        });
    match ran {
        Ok(exit) => exit.into(),
        Err(error) => {
            anstream::eprintln!("{ERROR}error:{ERROR:#} {error:#}");
            Exit::from(&error).into()
        }
    }
}
