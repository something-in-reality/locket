//! `locketd`: the program that a host runs, which is its kernel with the native components
//! `database` and `unsafe`. It notifies systemd once the kernel has started (`READY=1`), has it run
//! the components of a new system on SIGHUP, and stops it on SIGINT and SIGTERM.

use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use database::Database;
use identity::{Credential, Host};
use kernel::{Component, Directories, Kernel};
use schema::declaration::format;
use schema::{Name, Report, native};
use sd_notify::NotifyState;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;
use unsafe_::Unsafe;

mod socket;

/// A host's kernel.
#[derive(Debug, Parser)]
#[command(name = "locketd", version = identity::VERSION)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Runs the kernel until a signal.
    Run(Run),
    /// Checks that a component of a system loads.
    Check {
        /// The component's name.
        name: Name,
        /// Its file, which its host has in `/etc/locket/components`.
        file: PathBuf,
    },
}

#[derive(Debug, Args)]
struct Run {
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
    #[error("failed to read the components of the host's system")]
    Reload(#[source] io::Error),
    #[error("failed to read the component's file")]
    File(#[source] io::Error),
    #[error(transparent)]
    Component(kernel::Error),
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
    let done = match Arguments::parse().command {
        Command::Run(arguments) => run(arguments).await,
        Command::Check { name, file } => check(&name, &file).await,
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("error: {}", Report::new(&failure));
            ExitCode::FAILURE
        }
    }
}

async fn check(name: &Name, file: &Path) -> Result<(), Failure> {
    let component = std::fs::read(file).map_err(Failure::File)?;
    let component = serde_json::from_slice::<Component>(&component);
    let component = component.map_err(|error| Failure::File(error.into()))?;
    component.check(name).await.map_err(Failure::Component)
}

/// Runs the kernel until a signal, and then stops it, which closes the database.
async fn run(arguments: Run) -> Result<(), Failure> {
    let mut interrupt = signal(SignalKind::interrupt()).map_err(Failure::Signal)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(Failure::Signal)?;
    let mut hangup = signal(SignalKind::hangup()).map_err(Failure::Signal)?;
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
        .format(format(&release))
        .start()
        .await
        .map_err(Failure::Start)?;
    let listener = socket::open(&arguments.socket).map_err(|source| Failure::Socket {
        path: arguments.socket.clone(),
        source,
    })?;
    let ended = tokio::select! {
        _ = interrupt.recv() => Ok(()),
        _ = terminate.recv() => Ok(()),
        () = socket::serve(listener, &kernel) => Ok(()),
        failed = reload(&kernel, &mut hangup) => failed,
    };
    kernel.stop().await;
    ended
}

/// Tells systemd that the kernel serves, and has it run the components of a new system at each
/// `hangup`. Returns only an error.
async fn reload(kernel: &Kernel, hangup: &mut Signal) -> Result<(), Failure> {
    loop {
        sd_notify::notify(&[NotifyState::Ready]).map_err(Failure::Ready)?;
        hangup.recv().await;
        let reloading = NotifyState::monotonic_usec_now()
            .and_then(|now| sd_notify::notify(&[NotifyState::Reloading, now]));
        reloading.map_err(Failure::Ready)?;
        kernel.reload().map_err(Failure::Reload)?;
    }
}

/// Returns the directory of the release, which `LOCKET_COMPONENTS` names as this is built, or else
/// as it runs.
fn installed() -> Option<PathBuf> {
    option_env!("LOCKET_COMPONENTS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCKET_COMPONENTS").map(PathBuf::from))
}
