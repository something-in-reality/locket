//! `locketd`: the program that a host runs, which is its kernel with the native components
//! `database` and `unsafe`. It notifies systemd once the kernel has started (`READY=1`), and stops
//! it on SIGINT and SIGTERM.

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use database::Database;
use identity::{Credential, Host};
use kernel::{Directories, Kernel};
use schema::{Report, native};
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;
use unsafe_::Unsafe;

mod socket;

/// Runs a host's kernel until a signal.
#[derive(Debug, Parser)]
#[command(name = "locketd", version = identity::VERSION)]
struct Arguments {
    /// The host's credential.
    #[arg(long)]
    credential: PathBuf,
    /// The directory that stores the state of each component and of the kernel.
    #[arg(long)]
    state: PathBuf,
    /// The UDP port the host's endpoint binds on IPv4, which the host's firewall opens; any port
    /// if not given.
    #[arg(long)]
    port: Option<u16>,
    /// The Unix socket through which the host's programs reach the kernel.
    #[arg(long, default_value = net::local::SOCKET)]
    socket: PathBuf,
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("`LOCKET_COMPONENTS` is not set")]
    Release,
    #[error("failed to read credential at `{}`", path.display())]
    Credential {
        path: PathBuf,
        #[source]
        source: identity::Error,
    },
    #[error("failed to bind the endpoint")]
    Endpoint(#[source] net::Error),
    #[error("failed to open the socket `{}`", path.display())]
    Socket {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to start the kernel")]
    Start(#[source] kernel::Error),
    #[error("failed to notify systemd")]
    Ready(#[source] io::Error),
    #[error("failed to install signal handlers")]
    Signal(#[source] io::Error),
}

#[tokio::main]
async fn main() -> ExitCode {
    // `iroh_util` says at `info` that a connection is used, once for each call.
    let shown = Targets::new()
        .with_default(tracing::Level::INFO)
        .with_target("iroh_util", tracing::Level::WARN);
    let written = tracing_subscriber::fmt::layer().with_writer(io::stderr);
    tracing_subscriber::registry()
        .with(written)
        .with(shown)
        .init();
    match run(Arguments::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("error: {}", Report::new(&failure));
            ExitCode::FAILURE
        }
    }
}

/// Runs the kernel until a signal, and then stops it, which closes the database.
async fn run(arguments: Arguments) -> Result<(), Failure> {
    let mut interrupt = signal(SignalKind::interrupt()).map_err(Failure::Signal)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(Failure::Signal)?;
    let release = installed().ok_or(Failure::Release)?;
    let credential =
        Credential::<Host>::read(&arguments.credential).map_err(|source| Failure::Credential {
            path: arguments.credential.clone(),
            source,
        })?;
    let key = credential.seed().endpoint_key();
    let endpoint = net::Endpoint::bind(key, credential.relay().cloned(), arguments.port).await;
    let endpoint = endpoint.map_err(Failure::Endpoint)?;
    let directories = Directories {
        root: "/".into(),
        state: arguments.state,
    };
    let kernel = Kernel::host(credential, endpoint, directories)
        .native(native::DATABASE, Database::new)
        .native(native::UNSAFE, Unsafe::new)
        .release(release)
        .start()
        .await
        .map_err(Failure::Start)?;
    let listener = socket::open(&arguments.socket).map_err(|source| Failure::Socket {
        path: arguments.socket.clone(),
        source,
    })?;
    let ready = sd_notify::notify(&[sd_notify::NotifyState::Ready]).map_err(Failure::Ready);
    if ready.is_ok() {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            () = socket::serve(listener, &kernel) => {}
        }
    }
    kernel.stop().await;
    ready
}

/// Returns the directory of the release, which `LOCKET_COMPONENTS` names as this is built, or else
/// as it runs.
fn installed() -> Option<PathBuf> {
    option_env!("LOCKET_COMPONENTS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCKET_COMPONENTS").map(PathBuf::from))
}
