//! The host process, on Linux: its command line, its protocol handlers and tasks, and the hidden
//! subcommands.

mod blobs;
mod builder;
mod converge;
mod install;
mod pass;
mod secrets;
mod switch;

use std::convert::Infallible;
use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use build::Input;
use clap::{Parser, Subcommand};
use identity::{Credential, Host, Id, Name};
use iroh::Endpoint;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh_mdns_address_lookup::MdnsAddressLookup;
use log::server::Server;
use log::{Log, Record};
use nix::{Daemon, StorePath};
use object::server::Store;
use protocol::admission::{self, Admission};
use protocol::{Declaration, Deploys, Statuses};
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;
use tracing::info;
use tracing_subscriber::prelude::*;

use install::Installer;

/// The fold of the `declaration` topic to its newest record.
type Declarations = tokio::sync::watch::Receiver<Option<Record<Declaration>>>;

/// The directory the host's secrets are opened into, which `lib.compose` links each destination
/// into.
const SECRETS: &str = "/run/belmont/secrets";

/// The directory exec finds each user's shpool socket in, as exec's NixOS module places it.
const SHPOOL: &str = "/run/shpool";

/// The command line.
#[derive(Debug, Parser)]
#[command(version, about = "Runs a NixOS host's part of its belmont cluster")]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

/// What the process runs.
#[derive(Debug, Subcommand)]
enum Command {
    /// Serves the host: its protocols on its endpoint, and its tasks.
    Serve {
        /// The host input, as TOML.
        #[arg(long)]
        config: PathBuf,
    },
    /// Switches the host to `system`, confirms the new process, and switches back on failure.
    #[command(hide = true)]
    Switch(switch::Switch),
    /// Prints the system of each host `builder` builds for, one line each.
    #[command(hide = true)]
    Evaluate {
        /// The store path of the declaration's directory.
        declaration: StorePath,
        /// The cluster's name.
        cluster: Name,
        /// The builder's host id.
        builder: Id<Host>,
    },
}

#[tokio::main]
pub(crate) async fn main() -> Result<()> {
    match Arguments::parse().command {
        Command::Serve { config } => serve(&config).await,
        Command::Switch(switch) => {
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .init();
            switch.run().await
        }
        Command::Evaluate {
            declaration,
            cluster,
            builder,
        } => evaluate(&declaration, &cluster, builder).await,
    }
}

/// Prints the system of each host `builder` builds for in the cluster `cluster` of the
/// declaration at `declaration`, one `build::Evaluation` line each.
async fn evaluate(declaration: &StorePath, cluster: &Name, builder: Id<Host>) -> Result<()> {
    let mut daemon = Daemon::connect().await?;
    let infra = nix::Tree::query(&mut daemon, declaration).await?;
    for evaluation in build::Cluster::new(infra, cluster)?
        .evaluate(builder)
        .await?
    {
        println!("{evaluation}");
    }
    Ok(())
}

/// Runs the host until systemd stops the process or a task fails.
///
/// The process binds the host's endpoint with its [`Admission`] as the hook, serves admission,
/// exec, and the log and the blob store when its roles name them, on one router, opens its
/// secrets, and tells systemd it is ready. It then folds the `declaration`, `deploy` and `status`
/// topics, hands the declaration fold to its admission, and runs converge, and on a host with a
/// blob store the keep loop and on a builder the builder, each a task of one set.
async fn serve(config: &Path) -> Result<()> {
    // Events at `info` and above reach the journal, or those `RUST_LOG` names.
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing_subscriber::filter::LevelFilter::INFO.into())
        .from_env_lossy();
    tracing_subscriber::registry()
        .with(tracing_journald::layer().context("connecting to the journal")?)
        .with(filter)
        .init();
    let input: Input = fs_err::read_to_string(config)?
        .parse()
        .with_context(|| format!("reading {} as the host input", config.display()))?;
    let credential = Credential::from_boot().context("reading the host's credential")?;
    let state = PathBuf::from(
        env::var_os("STATE_DIRECTORY")
            .context("expected $STATE_DIRECTORY, which systemd sets for the unit, found none")?,
    );
    let host = credential.seed().id();
    let admission = Admission::new(credential.cluster());

    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(credential.seed().endpoint_key())
        .address_lookup(MdnsAddressLookup::builder())
        .hooks(admission.clone())
        .bind()
        .await
        .context("binding the host's endpoint")?;
    let mut router = Router::builder(endpoint.clone()).accept(admission::ALPN, admission.clone());

    let server = if input.roles.log {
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

    let store = if input.roles.object || input.roles.builder.is_some() {
        let store = Store::open(state.join("blobs")).await?;
        router = router.accept(object::ALPN, store.clone());
        Some(store)
    } else {
        None
    };

    let signed = admission.clone();
    let users = input.users.iter().map(|user| user.as_str().to_owned());
    router = router.accept(
        exec::ALPN,
        exec::server::Server::new(
            move |endpoint| signed.is_signed(endpoint),
            users.collect(),
            SHPOOL,
        ),
    );

    let router = router.spawn();
    info!(id = %endpoint.id(), roles = ?input.roles, "serving");
    secrets::open(&input.files, credential.seed(), SECRETS.as_ref())?;
    sd_notify::notify(&[sd_notify::NotifyState::Ready]).context("notifying systemd")?;

    let declarations = log
        .fold(|newest: &mut Option<Record<Declaration>>, record| *newest = Some(record))
        .await?;
    admission.set_declarations(declarations.clone());
    let deploys = log.fold(Deploys::insert).await?;
    let statuses = log.fold(Statuses::insert).await?;
    let installer = Installer::new(endpoint.clone(), store.clone());

    let mut tasks: JoinSet<Result<Infallible>> = JoinSet::new();
    if let Some(server) = server {
        tasks.spawn(async move {
            server.closed().await;
            bail!("the log's store stopped writing after a failed commit")
        });
    }
    tasks.spawn(
        converge::Converge::new(host, &log, installer.clone(), state.clone()).run(
            declarations.clone(),
            deploys.clone(),
            statuses.clone(),
        ),
    );
    if let Some(store) = &store {
        let keep = blobs::Keep {
            store: store.clone(),
            endpoint: endpoint.clone(),
            host,
        };
        tasks.spawn(keep.run(declarations.clone(), deploys.clone(), statuses.clone()));
    }
    if let (Some(_), Some(store)) = (&input.roles.builder, &store) {
        let builder = builder::Builder::new(
            host,
            input.platform,
            credential.names().cluster.clone(),
            &state,
            store.clone(),
            &log,
        )?;
        tasks.spawn(builder.run(installer.clone(), declarations.clone(), deploys.clone()));
    }

    let mut terminate = signal(SignalKind::terminate()).context("handling SIGTERM")?;
    let result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        Some(ended) = tasks.join_next() => match ended? {
            Ok(never) => match never {},
            Err(error) => Err(error),
        },
    };
    router.shutdown().await.context("stopping the router")?;
    result
}
