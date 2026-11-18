//! The host process, on Linux: its command line, its parts, and the hidden subcommands.

mod admission;
mod blobs;
mod builder;
mod converge;
mod install;
mod pass;
mod secrets;
mod switch;
mod topology;

use std::convert::Infallible;
use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use build::Input;
use clap::{Parser, Subcommand};
use identity::{Credential, Host, Id, Name};
use iroh::Endpoint;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh_mdns_address_lookup::MdnsAddressLookup;
use log::Log;
use log::server::Server;
use nix::{Daemon, StorePath};
use object::server::Store;
use protocol::{Declaration, Deploy, Deploys, Newest, Status, Statuses};
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;
use tracing::info;
use tracing_subscriber::prelude::*;

use admission::Admission;
use install::Installer;
use topology::Sets;

/// The directory the host's secrets are opened into, which `lib.compose` links each destination
/// into.
const SECRETS: &str = "/run/belmont/secrets";

/// The directory exec finds each user's shpool socket in, as exec's NixOS module places it.
const SHPOOL: &str = "/run/shpool";

/// The command line.
#[derive(Debug, Parser)]
#[command(
    version,
    about = "Runs a NixOS host's part of its belmont cluster",
    subcommand_negates_reqs = true
)]
struct Arguments {
    #[command(subcommand)]
    command: Option<Command>,
    /// The host input, as TOML.
    #[arg(long, required = true)]
    config: Option<PathBuf>,
}

/// The hidden subcommands.
#[derive(Debug, Subcommand)]
enum Command {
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
    let arguments = Arguments::parse();
    match arguments.command {
        Some(Command::Switch(switch)) => {
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .init();
            switch.run().await
        }
        Some(Command::Evaluate {
            declaration,
            cluster,
            builder,
        }) => evaluate(&declaration, &cluster, builder).await,
        None => {
            let Some(config) = arguments.config else {
                unreachable!("clap requires --config without a subcommand");
            };
            serve(&config).await
        }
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

/// Runs the host's parts until systemd stops the process or a part fails.
async fn serve(config: &Path) -> Result<()> {
    // 1. Start. Events at `info` and above reach the journal, or those `RUST_LOG` names.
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
    let bootstrap = credential.bootstrap().clone();
    let sets = Sets::new(&Newest::default(), &bootstrap);

    // 2. Admission.
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(credential.seed().endpoint_key())
        .address_lookup(MdnsAddressLookup::builder())
        .hooks(Admission::new(sets.admitted()))
        .bind()
        .await
        .context("binding the host's endpoint")?;
    let mut router = Router::builder(endpoint.clone());

    // 3. The log.
    let server = if input.roles.log {
        let server = Server::open(state.join("log"), sets.access().borrow().clone())?;
        router = router.accept(log::ALPN, server.clone());
        Some(server)
    } else {
        None
    };
    let log = server.as_ref().map_or_else(
        || Log::new(endpoint.clone(), bootstrap.log.into()),
        |server| server.client(endpoint.id()),
    );

    // 4. The blob store, on a host that holds closures.
    let store = if input.roles.object || input.roles.builder.is_some() {
        let store = Store::open(state.join("blobs")).await?;
        router = router.accept(object::ALPN, store.clone());
        Some(store)
    } else {
        None
    };

    // 5. Exec.
    let users = input.users.iter().map(|user| user.as_str().to_owned());
    router = router.accept(
        exec::ALPN,
        exec::server::Server::new(sets.operators(), users.collect(), SHPOOL),
    );

    let router = router.spawn();
    info!(id = %endpoint.id(), roles = ?input.roles, "serving");

    // 6. Secrets.
    secrets::open(&input.files, credential.seed(), SECRETS.as_ref())?;

    // 7. Confirmation.
    sd_notify::notify(&[sd_notify::NotifyState::Ready]).context("notifying systemd")?;

    // 8. The folds.
    let declarations = log.fold::<Declaration, Newest<Declaration>>().await?;
    let deploys = log.fold::<Deploy, Deploys>().await?;
    let statuses = log.fold::<Status, Statuses>().await?;
    let installer = Installer::new(endpoint.clone(), store.clone(), bootstrap.clone());

    let mut tasks: JoinSet<Result<Infallible>> = JoinSet::new();
    if let Some(server) = server {
        tasks.spawn(topology::serve_log(server, sets.access()));
    }
    tasks.spawn(sets.follow(declarations.clone(), bootstrap.clone()));

    // 9. Converge.
    tasks.spawn(
        converge::Converge {
            host,
            log: log.clone(),
            installer: installer.clone(),
            state: state.clone(),
        }
        .run(declarations.clone(), deploys.clone(), statuses.clone()),
    );

    // 10. The keep loop.
    if let Some(store) = &store {
        let keep = blobs::Keep {
            store: store.clone(),
            endpoint: endpoint.clone(),
            host,
            bootstrap: bootstrap.clone(),
        };
        tasks.spawn(keep.run(declarations.clone(), deploys.clone(), statuses.clone()));
    }

    // 11. The builder.
    if let (Some(_), Some(store)) = (&input.roles.builder, &store) {
        let builder = builder::Builder::new(
            host,
            input.platform,
            credential.names().cluster.clone(),
            &state,
            store.clone(),
            log.clone(),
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
