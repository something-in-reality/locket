//! hostd's configuration, rendered by the `runtime` feature from the world.
//! hostd reads this one file and discovers nothing else; repo semantics live
//! in palm.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// This host's roster name.
    pub host: String,
    /// Path of the host's iroh key file.
    pub key: PathBuf,
    /// Store path of the control component.
    pub component: PathBuf,
    /// The cluster relay; absent until the relay host exists.
    pub relay: Option<String>,
    /// Every other roster member.
    #[serde(default)]
    pub peers: Vec<PeerEntry>,
    /// App components this host serves, each behind its own ALPN.
    #[serde(default)]
    pub components: Vec<ComponentEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerEntry {
    pub name: String,
    pub endpoint: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentEntry {
    pub name: String,
    /// Store path of the app's wasm artifact.
    pub path: PathBuf,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn roster(&self) -> Result<mesh::Roster> {
        mesh::Roster::parse(
            self.peers
                .iter()
                .map(|p| (p.name.as_str(), p.endpoint.as_str())),
            self.relay.as_deref(),
        )
    }
}
