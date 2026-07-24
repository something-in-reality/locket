//! 012-member's configuration, rendered by the cluster plane from the lock.
//! The daemon reads this one file and discovers nothing else; repo semantics
//! live in palm. No name of our own appears here — the daemon knows itself
//! by its endpoint id and finds its name in the roster.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::mesh;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Path of this member's iroh key file.
    pub key: PathBuf,
    /// Where the mesh homes: `"default"` (n0's public relays) or the owned
    /// relay's url. Absent until the cluster declares one.
    pub relay: Option<String>,
    /// The cluster log; absent until the log host exists.
    pub log: Option<Service>,
    /// The cluster database; absent until the database host exists.
    pub database: Option<Service>,
    /// The builder role's hosts; absent until the cluster names a builder.
    /// This member builds when its roster name appears here.
    pub builder: Option<Builder>,
    /// The object service: the durable holders and the grace window. This
    /// member replicates eagerly when its roster name appears in `hosts`.
    /// Absent: no declared holders, and the manifest's default grace.
    pub object: Option<Object>,
    /// The lock-distributed trust for pushed secrets, hex ed25519. Absent,
    /// pushes are refused rather than accepted unverified.
    pub deliver_key: Option<String>,
    /// Apps the lock places, each with its hosts; this member runs those
    /// whose list names its roster name.
    #[serde(default)]
    pub apps: Vec<App>,
    /// Every cluster member, this one included.
    pub members: Vec<MemberEntry>,
}

/// One placed app: the placement fact only — grants and artifacts arrive
/// with the store leg.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub name: String,
    pub hosts: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Builder {
    pub hosts: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Object {
    pub hosts: Vec<String>,
    #[serde(default = "default_grace_days")]
    pub grace_days: u32,
}

fn default_grace_days() -> u32 {
    palm::lock::manifest::DEFAULT_GRACE_DAYS
}

/// A cluster service: bridged onto its ALPN at the host running it; every
/// other member speaks the service's wire across the mesh.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// The roster name of the host running it.
    pub host: String,
    /// The at-home bridge target — the foreign server's loopback socket,
    /// dialed only on `host`.
    pub addr: std::net::SocketAddr,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberEntry {
    pub name: String,
    pub endpoint: String,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn roster(&self) -> Result<mesh::Roster> {
        mesh::Roster::parse(
            self.members
                .iter()
                .map(|m| (m.name.as_str(), m.endpoint.as_str())),
            self.relay.as_deref(),
        )
    }
}
