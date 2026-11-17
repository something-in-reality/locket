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
//! 4. The blob store, on a builder, an object host, the provisioner, and every host that carries a
//!    user: on the router, its collector protecting what the homes hold.
//! 5. Exec: its server on the router, answering the operator's endpoints.
//! 6. The homes: each user's document on the router, synced with the cluster's other hosts.
//! 7. The component host: on the router, serving the components in `--apps`, and forwarding a
//!    request for any other app to a host that runs it.
//! 8. Secrets: each sealed copy the input places, opened into `/run/belmont/secrets`.
//! 9. Confirmation: the router serves, and systemd is told the process is ready.
//! 10. The folds every host holds: the newest `Declaration`, the `Deploy`s and the `Status`es; the
//!     homes; and the HTTP listener on loopback, which routes `<app>.localhost` to its app.
//! 11. Converge: the system the newest `Deploy` names, installed and switched to, and the `Status`
//!     the log is missing.
//! 12. The keep loop, beside the blob store of a host that holds closures.
//! 13. The builder, on a builder.
//! 14. The provisioner and its tunnel's connector, on the provisioner's host.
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
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;
use tracing::info;
use tracing_subscriber::prelude::*;
use uzers::os::unix::UserExt as _;

use admission::Admission;
use install::Installer;
use topology::Sets;

/// The directory the host's secrets are opened into, which `lib.compose` links each destination
/// into.
const SECRETS: &str = "/run/belmont/secrets";

/// The address of the HTTP listener every host serves its apps on.
const LISTENER: &str = "127.0.0.1:80";

/// The purpose under which a host's seed derives its author key in each home document.
const HOME_AUTHOR: &str = "home/author";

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
    let sets = Sets::new(host.into(), &Newest::default(), &bootstrap);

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

    // 4. The blob store, on a host that holds closures or carries a user, the homes' collector
    // protecting what the homes hold.
    let roles = &input.roles;
    let holder = roles.object || roles.builder.is_some() || roles.provisioner.is_some();
    let (protect_handler, protect) = home::ProtectCallbackHandler::new();
    let store = if holder || !input.users.is_empty() {
        let store = Store::open(state.join("blobs"), [protect]).await?;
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

    // 6. The homes: each user's document, synced with the cluster's other hosts.
    let homes = match &store {
        Some(store) => {
            let mut homes = home::Server::builder(state.join("home"), protect_handler);
            for user in &input.users {
                homes = homes.home(home_config(user, &input.files, &credential, sets.peers())?);
            }
            let homes = homes.spawn(&endpoint, store.as_ref()).await?;
            router = router
                .accept(home::DOCS_ALPN, homes.docs())
                .accept(home::GOSSIP_ALPN, homes.gossip());
            Some(homes)
        }
        None => None,
    };

    // 7. The component host, which serves the components in `apps` and forwards the rest.
    let components = apps::Apps::new(apps, log.clone(), endpoint.clone(), sets.declarations())?;
    router = router.accept(apps::ALPN, components.clone());

    let router = router.spawn();
    info!(id = %endpoint.id(), apps = %apps.display(), roles = ?input.roles, "serving");

    // 8. Secrets.
    secrets::open(&input.files, credential.seed(), SECRETS.as_ref())?;

    // 9. Confirmation.
    sd_notify::notify(&[sd_notify::NotifyState::Ready]).context("notifying systemd")?;

    // 10. The folds.
    let declarations = log.fold::<Declaration, Newest<Declaration>>().await?;
    let deploys = log.fold::<Deploy, Deploys>().await?;
    let statuses = log.fold::<Status, Statuses>().await?;
    let held = store.clone().filter(|_| holder);
    let installer = Installer::new(endpoint.clone(), held.clone(), bootstrap.clone());

    let mut tasks: JoinSet<Result<Infallible>> = JoinSet::new();
    if let Some(server) = server {
        tasks.spawn(topology::serve_log(server, sets.access()));
    }
    tasks.spawn(sets.follow(declarations.clone(), bootstrap.clone()));
    if let Some(homes) = homes {
        tasks.spawn(async move {
            homes.run().await?;
            anyhow::bail!("the homes ended")
        });
    }
    let listener = TcpListener::bind(LISTENER)
        .await
        .with_context(|| format!("binding the HTTP listener at {LISTENER}"))?;
    tasks.spawn(async move {
        components.serve(listener).await?;
        anyhow::bail!("the HTTP listener ended")
    });

    // 11. Converge.
    tasks.spawn(
        converge::Converge {
            host,
            log: log.clone(),
            installer: installer.clone(),
            state: state.clone(),
        }
        .run(declarations.clone(), deploys.clone(), statuses.clone()),
    );

    // 12. The keep loop.
    if let Some(store) = &held {
        let keep = blobs::Keep {
            store: store.clone(),
            endpoint: endpoint.clone(),
            host,
            bootstrap: bootstrap.clone(),
        };
        tasks.spawn(keep.run(declarations.clone(), deploys.clone(), statuses.clone()));
    }

    // 13. The builder.
    if let (Some(_), Some(store)) = (&input.roles.builder, &held) {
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

    // 14. The provisioner.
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

/// Returns `user`'s home as this host holds it: the user's home directory, the document's key
/// opened from its sealed copy, this host's author key, `peers`, and the destinations of the
/// sealed files `files` places below the home, which never sync.
fn home_config(
    user: &lock::User,
    files: &[lock::placement::File],
    credential: &Credential,
    peers: tokio::sync::watch::Receiver<std::collections::BTreeSet<identity::EndpointId>>,
) -> Result<home::Config> {
    let name = user.name.as_str();
    let root = uzers::get_user_by_name(name)
        .with_context(|| format!("expected the unix user `{name}`, found none"))?
        .home_dir()
        .to_owned();
    let parts = user.home.associated_data.each_ref().map(String::as_bytes);
    let key = credential
        .seed()
        .open(&parts, &user.home.sealed)
        .with_context(|| format!("opening `{name}`'s home key"))?;
    let namespace = <[u8; 32]>::try_from(key.as_slice()).with_context(|| {
        format!(
            "expected `{name}`'s home key of 32 bytes, found {}",
            key.len()
        )
    })?;
    let excluded = files
        .iter()
        .filter(|file| matches!(file.content, lock::placement::Content::Copy(_)))
        .filter_map(|file| Path::new(&file.destination).strip_prefix(&root).ok())
        .map(Path::to_path_buf)
        .collect();
    Ok(home::Config {
        root,
        namespace: zeroize::Zeroizing::new(namespace),
        author: credential.seed().derive_key(HOME_AUTHOR),
        host: credential.names().host.to_string(),
        peers,
        excluded,
    })
}
