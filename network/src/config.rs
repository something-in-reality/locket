//! 012-network's configuration, rendered by the cluster plane from the lock.
//! The daemon reads this one file and discovers nothing else; repo semantics
//! live in palm.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::network;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// This host's roster name.
    pub host: String,
    /// Path of the host's iroh key file.
    pub key: PathBuf,
    /// Where the mesh homes: `"default"` (n0's public relays) or the owned
    /// relay's url. Absent until the cluster declares one.
    pub relay: Option<String>,
    /// The cluster log; absent until the log host exists.
    pub log: Option<Service>,
    /// The cluster cache; absent until the cache host exists.
    pub cache: Option<Service>,
    /// The cluster database; absent until the database host exists.
    pub database: Option<Service>,
    /// Every other roster member.
    #[serde(default)]
    pub peers: Vec<PeerEntry>,
}

/// A loopback service fronted on the mesh: served where it runs, carried to
/// the same loopback address everywhere else.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// The roster name of the host running it.
    pub host: String,
    /// The loopback socket every client dials.
    pub addr: std::net::SocketAddr,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerEntry {
    pub name: String,
    pub endpoint: String,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn roster(&self) -> Result<network::Roster> {
        network::Roster::parse(
            self.peers
                .iter()
                .map(|p| (p.name.as_str(), p.endpoint.as_str())),
            self.relay.as_deref(),
        )
    }
}
