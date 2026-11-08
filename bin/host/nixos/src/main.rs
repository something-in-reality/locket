//! belmont-nixos: a NixOS host's one belmont process.
//!
//! It reads the host input from `--config`, and the host's credential, which systemd hands it as
//! `belmont`. It binds the host's one endpoint under the key the credential's seed derives,
//! admitting the cluster's members and the cluster's endpoint, and one router serves each role the
//! topology gives the host: the log, and on the builder's and object hosts the blob store. The
//! blob store holds exactly the closures the log references, and the builder follows infra's main.
//! State lives in `$STATE_DIRECTORY`, every event goes to the journal, and the process runs until
//! systemd stops it or a role fails, when it exits and systemd restarts it.

mod admission;
mod blobs;
mod builder;
#[cfg(test)]
mod replay;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow};
use build::Input;
use clap::Parser;
use identity::{Credential, EndpointId, Host, Id};
use iroh::Endpoint;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use lock::role::{Role, Topology};
use log::server::Server;
use log::{Access, Log, Payload as _};
use object::server::Store;
use protocol::{Deploy, Status};
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;
use tracing::info;
use tracing_subscriber::prelude::*;

use admission::Admission;
use builder::Builder;

/// The command line.
#[derive(Debug, Parser)]
#[command(version, about = "Runs a NixOS host's part of its belmont cluster")]
struct Arguments {
    /// The host input, as TOML: the host's system, the cluster's topology, and the inputs of the
    /// roles the host holds.
    #[arg(long)]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(tracing_journald::layer().context("connecting to the journal")?)
        .init();
    let arguments = Arguments::parse();
    let input: Input = fs_err::read_to_string(&arguments.config)?
        .parse()
        .with_context(|| format!("reading {} as the host input", arguments.config.display()))?;
    let credential = Credential::from_boot().context("reading the host's credential")?;
    let state = directory("STATE_DIRECTORY")?;
    let id = credential.seed().id();
    let topology = input.topology.clone().unwrap_or_default();
    let roles: BTreeSet<Role> = topology
        .roles
        .iter()
        .filter(|(_, hosts)| hosts.contains(&id))
        .map(|(role, _)| *role)
        .collect();

    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(credential.seed().endpoint_key())
        .hooks(Admission::new(
            input.topology.as_ref(),
            credential.cluster(),
        ))
        .bind()
        .await
        .context("binding the host's endpoint")?;
    let mut router = Router::builder(endpoint.clone());

    let server = if roles.contains(&Role::Log) {
        Some(Server::open(state.join("log"), access(&topology))?)
    } else {
        None
    };
    if let Some(server) = &server {
        router = router.accept(log::ALPN, server.clone());
    }
    let log = match &server {
        Some(server) => server.client(endpoint.id()),
        None => Log::new(endpoint.clone(), log_host(&topology, &credential)),
    };

    let store = if roles.contains(&Role::Builder) || roles.contains(&Role::Object) {
        Some(Store::open(state.join("blobs")).await?)
    } else {
        None
    };
    if let Some(store) = &store {
        router = router.accept(object::ALPN, store.clone());
    }
    let router = router.spawn();
    info!(id = %endpoint.id(), ?roles, "serving the host's roles");

    let mut tasks = JoinSet::new();
    if let Some(store) = &store {
        let holders = holders(&topology, endpoint.id());
        tasks.spawn(blobs::hold(
            store.clone(),
            log.clone(),
            endpoint.clone(),
            holders,
        ));
        if roles.contains(&Role::Builder) {
            let inputs = input
                .builder
                .as_ref()
                .context("expected the builder's inputs in the host input of the builder's host")?;
            let builder = Builder::new(&state.join("builder"), inputs, &credential, store.clone())?;
            tasks.spawn(builder.run(log.clone()));
        }
    }

    let mut terminate = signal(SignalKind::terminate()).context("handling SIGTERM")?;
    let closed = async {
        match &server {
            Some(server) => server.closed().await,
            None => std::future::pending().await,
        }
    };
    let result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        () = closed => Err(anyhow!("the log's store stopped writing after a failed commit")),
        Some(ended) = tasks.join_next() => match ended? {
            Ok(never) => match never {},
            Err(error) => Err(error),
        },
    };
    router.shutdown().await.context("stopping the router")?;
    if let Some(store) = store {
        store.shutdown().await?;
    }
    result
}

/// Returns the log's access table: `deploy` written by the builder's host, and `status` by every
/// host.
fn access(topology: &Topology) -> Access {
    let endpoints = |ids: &[Id<Host>]| ids.iter().map(|id| EndpointId::from(*id)).collect();
    let builders = topology
        .roles
        .get(&Role::Builder)
        .map_or(&[][..], Vec::as_slice);
    let hosts: Vec<Id<Host>> = topology.members.iter().copied().collect();
    Access(BTreeMap::from([
        (Deploy::TOPIC.to_owned(), endpoints(builders)),
        (Status::TOPIC.to_owned(), endpoints(&hosts)),
    ]))
}

/// Returns the endpoint of the host that holds the log: the topology's, or the credential's
/// before the host's first closure names one.
fn log_host(topology: &Topology, credential: &Credential) -> EndpointId {
    topology
        .roles
        .get(&Role::Log)
        .and_then(|hosts| hosts.first())
        .copied()
        .unwrap_or(credential.bootstrap().log)
        .into()
}

/// Returns the other hosts that hold closures: the builder's and the object hosts, beside `own`.
fn holders(topology: &Topology, own: EndpointId) -> Vec<EndpointId> {
    let holders: BTreeSet<EndpointId> = [Role::Builder, Role::Object]
        .iter()
        .filter_map(|role| topology.roles.get(role))
        .flatten()
        .map(|id| EndpointId::from(*id))
        .filter(|holder| *holder != own)
        .collect();
    holders.into_iter().collect()
}

/// Returns the directory systemd names in `variable` for the unit.
fn directory(variable: &str) -> Result<PathBuf> {
    env::var_os(variable).map(PathBuf::from).with_context(|| {
        format!("expected ${variable}, which systemd sets for the unit, found none")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // The log's access table of the fixture cluster: local-server builds and writes `deploy`, and
    // both hosts write `status`.
    #[test]
    fn access_names_the_builders_host_and_every_host() {
        let id = |text: &str| text.parse::<Id<Host>>().expect("an id");
        let (dev, server) = (
            id("fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"),
            id("ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98"),
        );
        let topology = Topology {
            roles: BTreeMap::from([
                (Role::Log, vec![dev]),
                (Role::Object, vec![server]),
                (Role::Builder, vec![server]),
            ]),
            members: BTreeSet::from([dev, server]),
        };
        let access = access(&topology);
        assert!(access.writes(server.into(), Deploy::TOPIC));
        assert!(!access.writes(dev.into(), Deploy::TOPIC));
        assert!(access.writes(dev.into(), Status::TOPIC));
        assert!(access.writes(server.into(), Status::TOPIC));
        assert_eq!(access.0.len(), 2);
    }
}
