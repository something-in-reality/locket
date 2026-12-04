//! `locket-daemon`: a host's locket daemon ([`daemon::Cli`]).

use std::process::ExitCode;

use clap::{CommandFactory as _, Parser as _};
use daemon::Cli;

fn main() -> ExitCode {
    // The process's one TLS provider, for the dependencies that take the process default.
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("no provider is installed before `main`'s");
    clap_complete::CompleteEnv::with_factory(Cli::command).complete();
    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the runtime builds");
    match runtime.block_on(cli.run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:?}");
            ExitCode::FAILURE
        }
    }
}
