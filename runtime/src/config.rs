//! runtimed's configuration: the one file the unit reads, rendered by the cluster plane from placement.
//! One component, one topic, one log — an app's whole binding, discovered nowhere else.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The app's name; also its durable consumer id — the committed offset resumes under it.
    pub app: String,
    /// Path to the app's wasm component.
    pub component: PathBuf,
    /// The topic this app consumes.
    pub topic: String,
    /// The topics this app may produce to — the grant the host enforces on
    /// every `producer.send`. Empty: a pure consumer.
    #[serde(default)]
    pub produce: Vec<String>,
    /// The log broker address.
    #[serde(default = "default_log")]
    pub log: String,
}

fn default_log() -> String {
    event_log::LOCAL.to_owned()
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
    fn log_defaults_to_local() {
        let cfg: Config = toml::from_str(
            r#"
            app = "collector"
            component = "/lib/collector.wasm"
            topic = "readings"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.app, "collector");
        assert_eq!(cfg.topic, "readings");
        assert_eq!(cfg.log, "127.0.0.1:8012");
    }

    #[test]
    fn log_is_overridable() {
        let cfg: Config = toml::from_str(
            r#"
            app = "collector"
            component = "/lib/collector.wasm"
            topic = "readings"
            log = "127.0.0.1:9012"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.log, "127.0.0.1:9012");
    }

    #[test]
    fn unknown_field_is_rejected() {
        assert!(
            toml::from_str::<Config>(
                r#"
                app = "x"
                component = "/x.wasm"
                topic = "t"
                bogus = 1
                "#,
            )
            .is_err()
        );
    }
}
