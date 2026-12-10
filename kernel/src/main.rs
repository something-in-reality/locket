//! `locket-kernel`: the program a host runs, its kernel until a signal ends it.
//!
//! Its endpoint binds the UDP port `--port` names, or any port. Its release is the directory `LOCKET_COMPONENTS` names, as
//! built or else as set. Once the kernel has started, it tells systemd it is ready (`READY=1`),
//! where systemd runs it. A failure prints `error:` and its chain on one line, and exits 1.

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use identity::{Credential, Host};
use kernel::{Directories, Kernel};
use schema::Report;
use tokio::signal::unix::{SignalKind, signal};

/// Runs a host's kernel until a signal.
#[derive(Debug, Parser)]
#[command(name = "locket-kernel", version = identity::VERSION)]
struct Arguments {
    /// The host's credential.
    #[arg(long)]
    credential: PathBuf,
    /// The directory of each component's state and the kernel's own.
    #[arg(long)]
    state: PathBuf,
    /// The UDP port the host's endpoint binds on IPv4, which its firewall opens; any where
    /// unnamed.
    #[arg(long)]
    port: Option<u16>,
}

/// What the program fails at.
#[derive(Debug, thiserror::Error)]
enum Failure {
    /// The release is named neither at build time nor in the environment.
    #[error("no release: `LOCKET_COMPONENTS` is not set")]
    Release,
    /// The credential does not read.
    #[error("failed to read the credential `{}`", path.display())]
    Credential {
        path: PathBuf,
        #[source]
        source: identity::Error,
    },
    /// The endpoint does not bind.
    #[error("failed to bind the endpoint")]
    Endpoint(#[source] net::Error),
    /// The kernel does not start.
    #[error("failed to start the kernel")]
    Start(#[source] kernel::Error),
    /// systemd is not told the kernel is ready.
    #[error("failed to tell systemd the kernel is ready")]
    Ready(#[source] io::Error),
    /// The signals are not watched.
    #[error("failed to watch for signals")]
    Signal(#[source] io::Error),
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(io::stderr)
        .init();
    match run(Arguments::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("error: {}", Report::new(&failure));
            ExitCode::FAILURE
        }
    }
}

/// Runs the kernel of the host whose credential is the file `arguments.credential`, its state
/// under `arguments.state`, until SIGINT or SIGTERM.
async fn run(arguments: Arguments) -> Result<(), Failure> {
    let release = option_env!("LOCKET_COMPONENTS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCKET_COMPONENTS").map(PathBuf::from))
        .ok_or(Failure::Release)?;
    let credential =
        Credential::<Host>::read(&arguments.credential).map_err(|source| Failure::Credential {
            path: arguments.credential.clone(),
            source,
        })?;
    let endpoint = net::Endpoint::builder(credential.seed().endpoint_key())
        .relay(credential.relay().cloned())
        .port(arguments.port)
        .alpns(kernel::ALPNS)
        .bind()
        .await
        .map_err(Failure::Endpoint)?;
    let directories = Directories {
        root: "/".into(),
        state: arguments.state,
    };
    let kernel = Kernel::host(credential, endpoint, directories)
        .release(release)
        .start()
        .await
        .map_err(Failure::Start)?;
    sd_notify::notify(&[sd_notify::NotifyState::Ready]).map_err(Failure::Ready)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(Failure::Signal)?;
    tokio::select! {
        interrupted = tokio::signal::ctrl_c() => interrupted.map_err(Failure::Signal)?,
        _ = terminate.recv() => {}
    }
    drop(kernel);
    Ok(())
}
