//! `locketd`: the program a host runs. It runs the host's kernel, with the native component
//! `database`, until a signal stops it.
//!
//! The database keeps its store under `database` in the state directory, and its bodies in
//! `database/bodies` where the locket has no bucket. The endpoint binds the UDP port given by
//! `--port`, or any port. The release is the directory named by `LOCKET_COMPONENTS`, taken from the
//! build if set there, otherwise from the environment. It handles SIGINT and SIGTERM before it
//! starts the kernel. Once the kernel has started, it notifies systemd that it is ready (`READY=1`)
//! if systemd runs it, and from then on it stops the kernel before it exits. On failure it prints
//! `error:` and the error chain on one line, and exits 1.

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use database::Database;
use identity::{Credential, Host};
use kernel::{Directories, Kernel};
use object_store::local::LocalFileSystem;
use schema::{Report, native};
use tokio::signal::unix::{SignalKind, signal};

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
}

/// An error that stops the program.
#[derive(Debug, thiserror::Error)]
enum Failure {
    /// The release is set neither at build time nor in the environment.
    #[error("`LOCKET_COMPONENTS` is not set")]
    Release,
    /// The credential cannot be read.
    #[error("failed to read credential at `{}`", path.display())]
    Credential {
        path: PathBuf,
        #[source]
        source: identity::Error,
    },
    /// The endpoint fails to bind.
    #[error("failed to bind the endpoint")]
    Endpoint(#[source] net::Error),
    /// The directory of the database's bodies cannot be created.
    #[error("failed to create `{}`", path.display())]
    Directory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// The directory of the database's bodies cannot be opened.
    #[error("failed to open the database's bodies at `{}`", path.display())]
    Bodies {
        path: PathBuf,
        #[source]
        source: object_store::Error,
    },
    /// The kernel fails to start.
    #[error("failed to start the kernel")]
    Start(#[source] kernel::Error),
    /// Notifying systemd that the kernel is ready fails.
    #[error("failed to notify systemd")]
    Ready(#[source] io::Error),
    /// Installing the signal handlers fails.
    #[error("failed to install signal handlers")]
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

/// Runs the kernel of the host whose credential is in the file `arguments.credential`, with its
/// state under `arguments.state`, until SIGINT or SIGTERM, then stops it, which closes the
/// database.
async fn run(arguments: Arguments) -> Result<(), Failure> {
    let mut interrupt = signal(SignalKind::interrupt()).map_err(Failure::Signal)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(Failure::Signal)?;
    let release = installed().ok_or(Failure::Release)?;
    let credential =
        Credential::<Host>::read(&arguments.credential).map_err(|source| Failure::Credential {
            path: arguments.credential.clone(),
            source,
        })?;
    let endpoint = net::Endpoint::builder(credential.seed().endpoint_key())
        .relay(credential.relay().cloned())
        .port(arguments.port)
        .bind()
        .await
        .map_err(Failure::Endpoint)?;
    let directories = Directories {
        root: "/".into(),
        state: arguments.state,
    };
    let host = credential.names().host.clone();
    let directory = directories.state.join(native::DATABASE.as_str());
    let path = directory.join("bodies");
    std::fs::create_dir_all(&path).map_err(|source| Failure::Directory {
        path: path.clone(),
        source,
    })?;
    let bodies = LocalFileSystem::new_with_prefix(&path).map_err(|source| Failure::Bodies {
        path: path.clone(),
        source,
    })?;
    let database = Database::new(Some(host), directory, Arc::new(bodies));
    let kernel = Kernel::host(credential, endpoint, directories)
        .native(native::DATABASE, database)
        .release(release)
        .start()
        .await
        .map_err(Failure::Start)?;
    let ready = sd_notify::notify(&[sd_notify::NotifyState::Ready]).map_err(Failure::Ready);
    if ready.is_ok() {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    }
    kernel.stop().await;
    ready
}

/// Returns the directory of the release this build is installed with: the directory that
/// `LOCKET_COMPONENTS` names in the build environment, otherwise in the runtime environment.
fn installed() -> Option<PathBuf> {
    option_env!("LOCKET_COMPONENTS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCKET_COMPONENTS").map(PathBuf::from))
}
