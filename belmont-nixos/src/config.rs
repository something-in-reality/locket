//! belmont-nixos's configuration: what the closure tells the daemon that the
//! credential and the log do not. One interface, two expressions — this parser
//! and the nix module one directory away that renders it. No file at all is a
//! host running the generic image, which runs on the values it bootstraps
//! with.

use std::path::Path;

use anyhow::{Context, Result};
use mesh::EndpointId;
use object::Retention;
use protocol::Credential;
use serde::Deserialize;

#[derive(Debug, Default)]
pub struct Config {
    /// The log hosts as the lock derived them — what supersedes the values
    /// the credential bootstraps with, so a relocated log reaches this host as
    /// an ordinary deploy.
    log: Vec<EndpointId>,
    object: Option<Object>,
    builder: Option<Builder>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    log: Vec<String>,
    object: Option<Object>,
    builder: Option<Builder>,
}

/// The object service's retention policy — rendered exactly onto its hosts.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Object {
    #[serde(rename = "grace-days")]
    grace_days: u32,
}

/// The builder task's environment — rendered exactly onto the lock's builder
/// hosts, so its presence enables the task: the same presence-in-a-list rule
/// every role reads by, materialised through composition.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Builder {
    /// The data repo's declared git url — where BUILD revisions are fetched.
    pub repo: String,
    /// Every builder host's public signing half, in nix's
    /// `trusted-public-keys` form: the seed's derivation at compose, so a
    /// closure this task builds trusts the same set whichever builder
    /// produced it. This host derives its own half from its credential and
    /// finds it here.
    pub trusted: Vec<String>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let file: File =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let log = file
            .log
            .iter()
            .map(|id| {
                id.parse().with_context(|| {
                    format!("`{id}` in the config's log endpoints is no endpoint id")
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            log,
            object: file.object,
            builder: file.builder,
        })
    }

    /// The log hosts to dial: from the config the closure carries when it
    /// names one, the values the credential bootstraps with otherwise.
    pub fn log_hosts(&self, credential: &Credential) -> Vec<EndpointId> {
        if self.log.is_empty() {
            credential.log.clone()
        } else {
            self.log.clone()
        }
    }

    /// What this host keeps beyond the rooted set: the declared grace window
    /// where the closure carries the object policy, rootedness everywhere
    /// else. Fixed here, never declared.
    pub fn retention(&self) -> Retention {
        match &self.object {
            Some(object) => Retention::GraceDays(object.grace_days),
            None => Retention::Rooted,
        }
    }

    /// The builder task's environment — present exactly when the lock names
    /// this host a builder.
    pub fn builder(&self) -> Option<&Builder> {
        self.builder.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use protocol::HostRoot;

    use super::*;

    fn endpoint(n: u8) -> EndpointId {
        mesh::SecretKey::from_bytes(&[n; 32]).public()
    }

    fn credential() -> Credential {
        Credential {
            host_root: HostRoot::new([7; 32]),
            cluster: "dev".into(),
            host: "dev-3".into(),
            log: vec![endpoint(1)],
        }
    }

    fn load(text: &str) -> Result<Config> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("belmont-nixos.toml");
        std::fs::write(&path, text).unwrap();
        Config::load(&path)
    }

    #[test]
    fn a_rendered_config_supersedes_the_bootstrap_values() {
        let config = load(&format!(
            "log = [\"{}\"]\n[object]\ngrace-days = 30\n",
            endpoint(2)
        ))
        .unwrap();
        assert_eq!(config.log_hosts(&credential()), vec![endpoint(2)]);
        assert_eq!(config.retention(), Retention::GraceDays(30));
    }

    /// The builder section enables the task: rendered onto builder hosts
    /// alone, absent everywhere else. It carries the trusted set the seed
    /// derived, because the task renders that set into every closure it
    /// builds and can derive only its own half of it.
    #[test]
    fn the_builder_task_is_gated_by_its_section() {
        let config = load(concat!(
            "[builder]\n",
            "repo = \"https://github.com/012-dev/infra.git\"\n",
            "trusted = [\"belmont-dev-metal:a=\", \"belmont-dev-worker:b=\"]\n",
        ))
        .unwrap();
        let builder = config.builder().unwrap();
        assert_eq!(builder.repo, "https://github.com/012-dev/infra.git");
        assert_eq!(
            builder.trusted,
            ["belmont-dev-metal:a=", "belmont-dev-worker:b="]
        );
        assert!(load("").unwrap().builder().is_none());
        assert!(Config::default().builder().is_none());
    }

    /// The generic image's system: no file, so no config — the values the
    /// credential bootstraps with, and the every-host rule.
    #[test]
    fn no_config_is_bootstrap_values_and_rootedness() {
        let config = Config::default();
        assert_eq!(config.log_hosts(&credential()), vec![endpoint(1)]);
        assert_eq!(config.retention(), Retention::Rooted);

        let empty = load("").unwrap();
        assert_eq!(empty.log_hosts(&credential()), vec![endpoint(1)]);
        assert_eq!(empty.retention(), Retention::Rooted);
    }

    #[test]
    fn a_malformed_endpoint_is_refused_by_name() {
        let err = format!("{:#}", load("log = [\"not-a-key\"]\n").unwrap_err());
        assert!(err.contains("not-a-key"), "{err}");
    }

    /// Drift guard: a field the nix module renders that this parser does not
    /// read would be a silent divergence — refused instead.
    #[test]
    fn an_unknown_field_is_refused() {
        assert!(load("relay = \"default\"\n").is_err());
    }
}
