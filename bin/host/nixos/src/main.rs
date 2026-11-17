//! belmont-nixos: a NixOS host's one belmont process.
//!
//! One endpoint, one router and one task set. Each part gives `main` an iroh `ProtocolHandler`, a
//! future, or both, and decides from the log's folds through `protocol`'s pure functions. The
//! process starts its parts in this order:
//!
//! 1. Start: journal logging at `info`, the host input from `--config`, the credential systemd
//!    hands it, and `$STATE_DIRECTORY`.
//! 2. Admission: the endpoint, bound under the host's key with n0's preset and mDNS, admitting
//!    what the newest `Declaration` names, and the bootstrap's before one is read.
//! 3. The log, on the log's host: its server on the router, its access table following the newest
//!    `Declaration`. Every other host reaches the log at the bootstrap's log host.
//! 4. The blob store, on a builder, an object host and the provisioner: on the router.
//! 5. Exec: its server on the router, answering the operator's endpoints.
//! 6. Secrets: each sealed copy the input places, opened into `/run/belmont/secrets`.
//! 7. Confirmation: the router serves, and systemd is told the process is ready.
//! 8. The folds every host holds: the newest `Declaration`, the `Deploy`s and the `Status`es.
//! 9. Converge: the system the newest `Deploy` names, installed and switched to, and the `Status`
//!    the log is missing.
//! 10. The keep loop, beside the blob store.
//! 11. The builder, on a builder.
//! 12. The provisioner and its tunnel's connector, on the provisioner's host.
//!
//! The process runs until systemd stops it or a part fails, when it exits and systemd restarts
//! it. The hidden subcommands are `switch`, the transient unit converge starts, and `evaluate`,
//! the evaluating half of `build`'s contract.

mod admission;
mod blobs;
mod builder;
mod converge;
mod install;
mod pass;
mod provisioner;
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
use protocol::{Declaration, Deploy, Deploys, Newest, Provision, Status, Statuses};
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
    /// The directory of the host's components, `<name>.wasm` each.
    #[arg(long, required = true)]
    apps: Option<PathBuf>,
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
async fn main() -> Result<()> {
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
            let (Some(config), Some(apps)) = (arguments.config, arguments.apps) else {
                unreachable!("clap requires --config and --apps without a subcommand");
            };
            serve(&config, &apps).await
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
async fn serve(config: &Path, apps: &Path) -> Result<()> {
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

    // 4. The blob store. The home sync supplies its protection callback here.
    let roles = &input.roles;
    let store = if roles.object || roles.builder.is_some() || roles.provisioner.is_some() {
        let store = Store::open(state.join("blobs"), []).await?;
        router = router.accept(object::ALPN, store.clone());
        Some(store)
    } else {
        None
    };

    // 5. Exec.
    let users = input.users.iter().map(|user| user.name.as_str().to_owned());
    router = router.accept(
        exec::ALPN,
        exec::server::Server::new(sets.operators(), users.collect(), SHPOOL),
    );

    // The home sync: its document protocols, here.
    // The component host: the components in `apps`, here.
    // The HTTP listener, here.
    let router = router.spawn();
    info!(id = %endpoint.id(), apps = %apps.display(), roles = ?input.roles, "serving");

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

    // 12. The provisioner.
    if let Some(inputs) = &input.roles.provisioner {
        let (provisioner, tunnel) =
            provisioner::Provisioner::new(inputs, &credential, log.clone())?;
        let provisions = log.fold::<Provision, Newest<Provision>>().await?;
        tasks.spawn(provisioner.run(installer.clone(), declarations.clone(), provisions));
        tasks.spawn(provisioner::connect(tunnel));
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
