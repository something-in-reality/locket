//! belmont-nixos's configuration: what the closure tells the daemon that the
//! credential and the log do not. One interface, two expressions — this parser
//! and the nix module one directory away that renders it. No file at all is a
//! host running the generic image, which runs on the values it bootstraps
//! with.

use std::path::Path;

use anyhow::{Context, Result};
use identity::EndpointId;
use object::Retention;
use protocol::Credential;
use serde::Deserialize;

/// What the closure tells the daemon that the credential and the log do not.
#[derive(Debug, Default)]
pub(crate) struct Config {
    /// The log hosts as the lock derived them — what supersedes the values
    /// the credential bootstraps with, so a relocated log reaches this host as
    /// an ordinary deploy.
    log: Vec<EndpointId>,
    /// The object service's retention policy, present on its hosts alone.
    object: Option<Object>,
    /// The builder task's configuration, present on its hosts alone.
    builder: Option<Builder>,
}

/// The file as it is written, before the endpoint ids are parsed.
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
    /// How many days an unrooted blob survives the fact that unrooted it.
    #[serde(rename = "grace-days")]
    grace_days: u32,
}

/// The builder task's configuration — rendered exactly onto the lock's
/// builder hosts, so its presence enables the task: the same
/// presence-in-a-list rule every role reads by, materialised through
/// composition. Its other expression is `belmont.builder` in
/// `services/builder/nix`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Builder {
    /// The data repo's declared git url — where the revisions published as
    /// `Head` are fetched from.
    pub repo: String,
    /// nix `--max-jobs`: concurrent derivations.
    pub jobs: u32,
    /// nix `--cores`: cores per derivation; 0 gives each job the machine.
    pub cores: u32,
}

impl Config {
    /// Reads the config the closure rendered at `path`.
    pub(crate) fn load(path: &Path) -> Result<Self> {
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

    /// Returns the log hosts to dial: from the config the closure carries
    /// when it names one, the values the credential bootstraps with
    /// otherwise.
    pub(crate) fn log_hosts(&self, credential: &Credential) -> Vec<EndpointId> {
        if self.log.is_empty() {
            credential.log.clone()
        } else {
            self.log.clone()
        }
    }

    /// Returns what this host keeps beyond the rooted set: the declared
    /// grace window where the closure carries the object policy, rootedness
    /// everywhere else.
    ///
    /// Fixed here, never declared.
    pub(crate) fn retention(&self) -> Retention {
        match &self.object {
            Some(object) => Retention::GraceDays(object.grace_days),
            None => Retention::Rooted,
        }
    }

    /// Returns the builder task's configuration — present exactly when the
    /// lock names this host a builder.
    pub(crate) fn builder(&self) -> Option<&Builder> {
        self.builder.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use identity::{Host, Seed};

    use super::*;

    /// Returns the endpoint id derived from the one-byte key `n`.
    fn endpoint(n: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[n; 32]).public()
    }

    /// Returns the credential a fixture host boots with.
    fn credential() -> Credential {
        Credential {
            seed: Seed::<Host>::from_bytes([7; 32]),
            cluster: "dev".parse().unwrap(),
            host: "dev-3".parse().unwrap(),
            log: vec![endpoint(1)],
        }
    }

    /// Returns `text` parsed as a config, through a file on disk.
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
    /// alone, absent everywhere else, and carrying the knobs its nix runs
    /// under.
    #[test]
    fn the_builder_task_is_gated_by_its_section() {
        let config = load(concat!(
            "[builder]\n",
            "repo = \"https://github.com/012-dev/infra.git\"\n",
            "jobs = 2\n",
            "cores = 4\n",
        ))
        .unwrap();
        let builder = config.builder().unwrap();
        assert_eq!(builder.repo, "https://github.com/012-dev/infra.git");
        assert_eq!((builder.jobs, builder.cores), (2, 4));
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
