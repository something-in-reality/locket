//! The unit's configuration: one file, machine-rendered from placement, binding every app this
//! host runs — component source, consumed topics, and the grants the host enforces. Grants are
//! lock facts passing through; nothing here is authored by hand.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::manifest::Role;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The log broker address.
    #[serde(default = "default_log")]
    pub log: String,
    /// The cluster database edge; used only by apps granted a role.
    #[serde(default)]
    pub database: Database,
    #[serde(default, rename = "app")]
    pub apps: Vec<App>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// The app's name: its durable consumer id, its database name, its credential leaf.
    pub name: String,
    /// Where the component's bytes come from (a path today; a content hash when the
    /// release fold lands).
    pub component: PathBuf,
    /// The topics delivered into the app's handler.
    pub consume: Vec<String>,
    /// The topics `producer.send` may name — the grant, refused per send otherwise.
    #[serde(default)]
    pub produce: Vec<String>,
    /// The role `connection.open` may name. Absent: no database, refused at open.
    pub database: Option<Role>,
}

/// Loopback-over-mesh coordinates plus the delivered credentials — the host holds them so the
/// app never sees anything secret-shaped.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Database {
    #[serde(default = "default_database_host")]
    pub host: String,
    #[serde(default = "default_database_port")]
    pub port: u16,
    /// One credential file per (app, role): `<secrets>/<app>.<role>`, delivered like log.token.
    #[serde(default = "default_database_secrets")]
    pub secrets: PathBuf,
}

impl Default for Database {
    fn default() -> Self {
        Database {
            host: default_database_host(),
            port: default_database_port(),
            secrets: default_database_secrets(),
        }
    }
}

fn default_log() -> String {
    event_log::LOCAL.to_owned()
}

fn default_database_host() -> String {
    "127.0.0.1".to_owned()
}

fn default_database_port() -> u16 {
    5432
}

fn default_database_secrets() -> PathBuf {
    PathBuf::from("/var/lib/secrets/database")
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_app_parses_with_defaults() {
        let cfg: Config = toml::from_str(
            r#"
            [[app]]
            name = "collector"
            component = "/lib/collector.wasm"
            consume = ["readings"]
            "#,
        )
        .unwrap();
        assert_eq!(cfg.log, "127.0.0.1:8012");
        assert_eq!(cfg.apps.len(), 1);
        assert!(cfg.apps[0].produce.is_empty());
        assert!(cfg.apps[0].database.is_none());
        assert_eq!(cfg.database.port, 5432);
    }

    #[test]
    fn grants_parse() {
        let cfg: Config = toml::from_str(
            r#"
            [[app]]
            name = "projection"
            component = "/lib/p.wasm"
            consume = ["readings"]
            produce = ["totals"]
            database = "write"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.apps[0].database, Some(Role::Write));
        assert_eq!(cfg.apps[0].produce, ["totals"]);
    }

    #[test]
    fn unknown_fields_are_rejected() {
        assert!(toml::from_str::<Config>("log = \"x\"\nbogus = 1").is_err());
    }
}
