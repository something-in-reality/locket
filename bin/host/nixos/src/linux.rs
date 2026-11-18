//! The host process, on Linux: its command line, its protocol handlers and tasks, and the hidden
//! subcommand.

mod backoff;
mod blobs;
mod builder;
mod converge;
mod install;
mod journal;
mod secrets;
mod switch;

use std::convert::Infallible;
use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use identity::Credential;
use iroh::Endpoint;
use iroh::protocol::Router;
use log::Log;
use log::server::Server;
use object::Store;
use protocol::admission::{self, Admission};
use protocol::process::Process;
use protocol::{Declaration, Deploys, Relay, Role, Statuses};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::info;
use tracing_subscriber::prelude::*;

use install::Installer;

/// The host process's unit, `services.belmont`'s.
const UNIT: &str = "belmont.service";

/// The transient unit a switch runs as.
const SWITCH_UNIT: &str = "belmont-switch.service";

/// The link to the system the host runs, which NixOS's activation writes.
const CURRENT_SYSTEM: &str = "/run/current-system";

/// The link to the system the host booted.
const BOOTED_SYSTEM: &str = "/run/booted-system";

/// The system profile, which names the boot loader's default.
const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// The longest a fold takes to hold a record this process appended.
const FOLDED: Duration = Duration::from_mins(1);

/// Returns once `fold` holds a record this process appended, which `holds` recognises, so the
/// task's next decision reads it.
///
/// # Errors
///
/// The fold outlasting [`FOLDED`], and the fold ending.
async fn folded<S>(fold: &mut watch::Receiver<S>, holds: impl FnMut(&S) -> bool) -> Result<()> {
    tokio::time::timeout(FOLDED, fold.wait_for(holds))
        .await
        .context("a fold holding the record this process appended")?
        .context("a fold ended")?;
    Ok(())
}

/// The events that reach the journal under the process's unit, and from it the `diagnostic`
/// topic, unless `RUST_LOG` names others: those at `info` and above, and of QUIC's state machine
/// and iroh's router their errors alone. The first warns of each path it gives up on, which
/// every client that leaves without closing its connection causes, and the second of each
/// connection no protocol took, which any endpoint that reaches the host's port causes. A
/// protocol's handler logs what its own connection did wrong.
const EVENTS: &str = "info,noq_proto=error,iroh::protocol=error";

/// The command line.
#[derive(Debug, Parser)]
#[command(version, about = "Runs a NixOS host's belmont process")]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

/// What the process runs.
#[derive(Debug, Subcommand)]
enum Command {
    /// Serves the host: its protocols on its endpoint, and its tasks.
    Serve {
        /// The process's configuration, as TOML.
        #[arg(long)]
        config: PathBuf,
        /// The link to the directory the host's secrets are opened into, which each secret's
        /// destination links through.
        #[arg(long)]
        secrets: PathBuf,
        /// The directory that holds each user's shpool socket.
        #[arg(long)]
        sessions: PathBuf,
    },
    /// Switches the host to `system`, confirms the new process, and switches back on failure.
    #[command(hide = true)]
    Switch(switch::Switch),
}

#[tokio::main]
pub(crate) async fn main() -> Result<()> {
    let arguments = Arguments::parse();
    let filter = env::var("RUST_LOG").unwrap_or_else(|_| EVENTS.to_owned());
    let filter = tracing_subscriber::EnvFilter::new(filter);
    tracing_subscriber::registry()
        .with(tracing_journald::layer().context("connecting to the journal")?)
        .with(filter)
        .init();
    match arguments.command {
        Command::Serve {
            config,
            secrets,
            sessions,
        } => serve(&config, &secrets, sessions).await,
        Command::Switch(switch) => switch.run().await,
    }
}

/// Runs the host until systemd stops the process or a task fails or panics, then shuts the router
/// down, which closes the blob store.
///
/// The process binds the host's endpoint on the relay its credential holds, or n0's, with its
/// [`Admission`] as the hook, serves admission, exec over the shpool sockets below `sessions`,
/// and the log and the blob store when its roles name them, on one router, opens its secrets
/// below the link `secrets`, and tells systemd it is ready. It then folds the `declaration`,
/// `deploy` and `status` topics, hands the declaration fold to its admission, and runs the
/// journal's forwarder and converge, on a host with a blob store the task that keeps its tags,
/// and on a builder the builder, each a task of one set.
async fn serve(config: &Path, secrets: &Path, sessions: PathBuf) -> Result<()> {
    let process: Process = fs_err::read_to_string(config)?.parse().with_context(|| {
        format!(
            "reading {} as the process's configuration",
            config.display()
        )
    })?;
    let credentials = env::var_os("CREDENTIALS_DIRECTORY").context(
        "expected $CREDENTIALS_DIRECTORY, which systemd sets for a unit that loads the `belmont` \
         credential, found none",
    )?;
    let credential = Credential::read(Path::new(&credentials).join(Credential::NAME))
        .context("reading the host's credential")?;
    let state = PathBuf::from(
        env::var_os("STATE_DIRECTORY")
            .context("expected $STATE_DIRECTORY, which systemd sets for the unit, found none")?,
    );
    let host = credential.seed().id();
    let admission = Admission::new(credential.cluster());

    let endpoint = Endpoint::builder(Relay::from(credential.relay().cloned()))
        .secret_key(credential.seed().endpoint_key())
        .hooks(admission.clone())
        .bind()
        .await
        .context("binding the host's endpoint")?;
    let mut router = Router::builder(endpoint.clone()).accept(admission::ALPN, admission.clone());

    let server = if process.roles.contains(&Role::Log) {
        let writes = admission.clone();
        let server = Server::open(state.join("log"), move |author, topic| {
            writes.writes(author, topic)
        })?;
        router = router.accept(log::ALPN, server.clone());
        Some(server)
    } else {
        None
    };
    let log = server.as_ref().map_or_else(
        || Log::new(endpoint.clone(), credential.log().into()),
        |server| server.client(endpoint.id()),
    );

    let store = if process.roles.contains(&Role::Object) || process.roles.contains(&Role::Builder) {
        let store = Store::open(state.join("blobs"), &endpoint).await?;
        router = router.accept(object::ALPN, store.clone());
        Some(store)
    } else {
        None
    };

    let signed = admission.clone();
    let users = process.users.iter().map(|user| user.as_str().to_owned());
    router = router.accept(
        exec::ALPN,
        exec::server::Server::new(
            move |endpoint| signed.is_signed(endpoint),
            users.collect(),
            sessions,
        ),
    );

    let router = router.spawn();
    info!(id = %endpoint.id(), roles = ?process.roles, "serving");
    secrets::open(&process.files, credential.seed(), secrets)?;
    let hangups = signal(SignalKind::hangup()).context("handling SIGHUP")?;
    sd_notify::notify(&[sd_notify::NotifyState::Ready]).context("notifying systemd")?;

    let declarations = log.fold(Declaration::newest).await?;
    admission.set_declarations(declarations.clone());
    let deploys = log.fold(Deploys::insert).await?;
    let statuses = log.fold(Statuses::insert).await?;
    let installer = Installer::new(endpoint.clone(), store.clone());

    let mut tasks: JoinSet<Result<Infallible>> = JoinSet::new();
    let units = [UNIT, SWITCH_UNIT].map(|unit| format!("--unit={unit}"));
    let (journal, forwarded) = journal::Journal::new(units, state.join("journal-cursor"), &log);
    tasks.spawn(journal.run(declarations.clone()));
    if let Some(server) = server {
        tasks.spawn(async move {
            server.closed().await;
            bail!("the log's store stopped writing after a failed commit")
        });
    }
    let converge = converge::Converge::new(host, &log, installer.clone(), state.clone())?;
    tasks.spawn(converge.run(
        declarations.clone(),
        deploys.clone(),
        statuses.clone(),
        hangups,
    ));
    if let Some(store) = &store {
        let tags = blobs::Tags {
            store: store.clone(),
            host,
        };
        tasks.spawn(tags.run(declarations.clone(), deploys.clone()));
    }
    if let Some(store) = &store
        && process.roles.contains(&Role::Builder)
    {
        let builder = builder::Builder::new(host, &state, store.clone(), &log, forwarded)?;
        tasks.spawn(builder.run(installer.clone(), declarations.clone(), deploys.clone()));
    }

    let mut terminate = signal(SignalKind::terminate()).context("handling SIGTERM")?;
    let result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        Some(ended) = tasks.join_next() => match ended {
            Ok(Ok(never)) => match never {},
            Ok(Err(error)) => Err(error),
            Err(panicked) => Err(panicked.into()),
        },
    };
    router.shutdown().await.context("stopping the router")?;
    result
}
