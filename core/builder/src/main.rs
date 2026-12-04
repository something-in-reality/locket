//! `locket-builder`: the core's unit `builder` ([`builder::Builder`]).

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use builder::Builder;
use clap::{CommandFactory as _, Parser};
use client::Client;
use client::identity::{Credential, Report};
use client::net::Backoff;
use tracing::info;
use tracing_subscriber::EnvFilter;

/// Takes the locket's jobs of this host's platform, builds them through the nix daemon and
/// appends each run.
#[derive(Debug, Parser)]
#[command(name = "locket-builder", version)]
struct Cli {
    /// The directory of the builder's blob store and of the running job's files
    #[arg(long, env = "STATE_DIRECTORY")]
    state: PathBuf,
    /// The unit's credential, in place of the credential `locket` systemd passes: on a Mac, the
    /// file the daemon places at `units/builder`
    #[arg(long)]
    credential: Option<PathBuf>,
}

fn main() -> ExitCode {
    clap_complete::CompleteEnv::with_factory(Cli::command).complete();
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .without_time()
        .init();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the runtime builds");
    match runtime.block_on(run(&cli.state, cli.credential.as_deref())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {}", Report::new(&error));
            ExitCode::from(if error.is_transient() { 75 } else { 1 })
        }
    }
}

/// What the builder's program fails at.
#[derive(Debug, thiserror::Error)]
enum Failure {
    /// nix's settings failed to read.
    #[error("failed to read nix's settings")]
    Settings(#[from] nix::Error),
    /// The unit's credential failed to read.
    #[error("failed to read the unit's credential")]
    Credential(#[from] client::identity::Error),
    /// The unit's client failed to connect.
    #[error("failed to connect")]
    Client(#[from] client::Error),
    /// The builder failed.
    #[error("failed to run the jobs")]
    Builder(#[from] builder::Error),
}

impl Failure {
    /// Returns whether the program may succeed if started again.
    fn is_transient(&self) -> bool {
        match self {
            Failure::Settings(source) => source.is_transient(),
            Failure::Credential(_) => false,
            Failure::Client(source) => source.is_transient(),
            Failure::Builder(source) => source.is_transient(),
        }
    }
}

/// Connects the unit's client, of the credential at `credential` or systemd's, with its blob store
/// in `state`, and runs the builder, as many jobs at once as nix's `max-jobs`, and one where it
/// is 0. While no `Declaration` names the unit, as on a host booted from the base image before
/// its own system names it a builder, it asks again after a wait doubling to a minute.
async fn run(state: &Path, credential: Option<&Path>) -> Result<(), Failure> {
    let max_jobs = nix::Config::show().await?.max_jobs();
    let jobs = NonZeroUsize::new(max_jobs).unwrap_or(NonZeroUsize::MIN);
    let mut waits = Backoff::new(Duration::from_secs(1), Duration::from_mins(1));
    let client = loop {
        let client = match credential {
            Some(path) => Client::builder(Credential::read(path)?),
            None => Client::from_systemd()?,
        };
        match client.blobs(state.join("blobs")).connect().await {
            Err(client::Error::Undeclared { .. }) => {
                info!("unit not declared: waiting for a declaration naming it");
                tokio::time::sleep(waits.next()).await;
            }
            connected => break connected?,
        }
    };
    Builder::new(client, state.join("jobs"), jobs).run().await?;
    Ok(())
}
