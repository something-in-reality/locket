//! `locket-gateway <configuration>`: the unit `gateway` ([`gateway::Gateway`]). systemd passes
//! its credential, `locket`, and its state directory, which holds the edge's certificates.

use std::collections::BTreeMap;
use std::net::Ipv6Addr;
use std::path::PathBuf;
use std::process::ExitCode;

use client::Client;
use client::identity::Report;
use gateway::{Certificates, Config, Gateway};
use tokio::net::TcpListener;
use tracing::error;
use tracing_subscriber::EnvFilter;

/// What the program fails at before it serves.
#[derive(Debug, thiserror::Error)]
enum Error {
    /// The arguments are not one configuration's path.
    #[error("usage: locket-gateway <configuration>")]
    Usage,
    /// systemd passed no state directory.
    #[error("no state directory: `$STATE_DIRECTORY` is unset")]
    State,
    /// A port cannot be bound.
    #[error("failed to bind port {port}")]
    Bind {
        /// The port.
        port: u16,
        /// The I/O error.
        source: std::io::Error,
    },
    /// The gateway cannot start.
    #[error(transparent)]
    Gateway(#[from] gateway::Error),
}

#[tokio::main]
async fn main() -> ExitCode {
    // The process's default TLS provider, for a dependency that builds its configuration on it.
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("no provider is installed before `main`'s");
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(Error::Usage) => {
            eprintln!("{}", Error::Usage);
            ExitCode::from(2)
        }
        Err(failure) => {
            error!("{}", Report::new(&failure));
            ExitCode::FAILURE
        }
    }
}

/// Reads the configuration, binds the edge's ports on every address, and serves until the unit
/// is no longer declared.
async fn run() -> Result<(), Error> {
    let mut arguments = std::env::args_os().skip(1);
    let (Some(path), None) = (arguments.next(), arguments.next()) else {
        return Err(Error::Usage);
    };
    let state = std::env::var_os("STATE_DIRECTORY").ok_or(Error::State)?;
    let gateway = Gateway::new(Config::read(path)?);
    let mut listeners = BTreeMap::new();
    for port in gateway.ports() {
        let bound = TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).await;
        let bound = bound.map_err(|source| Error::Bind { port, source })?;
        listeners.insert(port, bound);
    }
    let certificates = Certificates::acme(gateway.names(), &PathBuf::from(state));
    gateway
        .serve(Client::from_systemd, listeners, certificates)
        .await?;
    Ok(())
}
