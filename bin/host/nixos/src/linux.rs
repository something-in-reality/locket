//! The host process, on Linux: its command line, its protocol handlers and tasks, and the hidden
//! subcommand.

mod blobs;
mod builder;
mod converge;
mod install;
mod journal;
mod pass;
mod secrets;
mod switch;

use std::convert::Infallible;
use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use identity::Credential;
use iroh::Endpoint;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh_mdns_address_lookup::MdnsAddressLookup;
use lock::UserName;
use lock::placement::File;
use lock::role::Roles;
use log::server::Server;
use log::{Log, Record};
use object::server::Store;
use protocol::admission::{self, Admission};
use protocol::{Declaration, Deploys, Statuses};
use serde::Deserialize;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;
use tracing::info;
use tracing_subscriber::prelude::*;

use install::Installer;

/// The fold of the `declaration` topic to its newest record.
type Declarations = tokio::sync::watch::Receiver<Option<Record<Declaration>>>;

/// The link to the directory the host's secrets are opened into, which `lib.compose` links each
/// destination through.
const SECRETS: &str = "/run/belmont-secrets";

/// The directory exec finds each user's shpool socket in, as exec's NixOS module places it.
const SHPOOL: &str = "/run/shpool";

/// What the process reads of its host: the users exec runs as, the files whose sealed copies it
/// opens, and the roles the host holds. `services.belmont` renders it from the host's input, so a
/// change to anything else of the host leaves the process's unit unchanged.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    users: Vec<UserName>,
    files: Vec<File>,
    #[serde(default)]
    roles: Roles,
}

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
        /// The process's configuration, as TOML.
        #[arg(long)]
        config: PathBuf,
    },
    /// Switches the host to `system`, confirms the new process, and switches back on failure.
    #[command(hide = true)]
    Switch(switch::Switch),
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
    }
}

/// Runs the host until systemd stops the process or a task fails.
///
/// The process binds the host's endpoint with its [`Admission`] as the hook, serves admission,
/// exec, and the log and the blob store when its roles name them, on one router, opens its
/// secrets, and tells systemd it is ready. It then folds the `declaration`, `deploy` and `status`
/// topics, hands the declaration fold to its admission, and runs the journal's forwarder and
/// converge, and on a host with a blob store the keep loop and on a builder the builder, each a
/// task of one set.
async fn serve(config: &Path) -> Result<()> {
    // Events at `info` and above reach the journal, or those `RUST_LOG` names.
    let filter = tracing_subscriber::EnvFilter::builder()
        .with_default_directive(tracing_subscriber::filter::LevelFilter::INFO.into())
        .from_env_lossy();
    tracing_subscriber::registry()
        .with(tracing_journald::layer().context("connecting to the journal")?)
        .with(filter)
        .init();
    let input: Config = toml::from_str(&fs_err::read_to_string(config)?).with_context(|| {
        format!(
            "reading {} as the process's configuration",
            config.display()
        )
    })?;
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
    let hangups = signal(SignalKind::hangup()).context("handling SIGHUP")?;
    sd_notify::notify(&[sd_notify::NotifyState::Ready]).context("notifying systemd")?;

    let declarations = log
        .fold(|newest: &mut Option<Record<Declaration>>, record| *newest = Some(record))
        .await?;
    admission.set_declarations(declarations.clone());
    let deploys = log.fold(Deploys::insert).await?;
    let statuses = log.fold(Statuses::insert).await?;
    let installer = Installer::new(endpoint.clone(), store.clone());

    let mut tasks: JoinSet<Result<Infallible>> = JoinSet::new();
    let (journal, forwarded) =
        journal::Journal::new(journal::UNITS, state.join("journal-cursor"), &log);
    tasks.spawn(journal.run());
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
        let keep = blobs::Keep {
            store: store.clone(),
            endpoint: endpoint.clone(),
            host,
        };
        tasks.spawn(keep.run(declarations.clone(), deploys.clone()));
    }
    if let (Some(_), Some(store)) = (&input.roles.builder, &store) {
        let builder = builder::Builder::new(host, &state, store.clone(), &log, forwarded)?;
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
