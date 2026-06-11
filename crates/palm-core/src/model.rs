//! The world model — the single internal contract of the repo.
//!
//! Flow, one direction only:
//!
//! ```text
//! clusters/<c>.toml + hosts/ + features/   (human-written declarations)
//!        │
//!        ▼  `palm` — the one reader: walk, validate, derive, enumerate
//! world.json                               (generated, committed, never hand-edited)
//!        │
//!        ▼  palm/nix/world.nix — the one interpreter
//! nixosConfigurations                      (closures)
//! ```
//!
//! `Manifest` is what a human writes; `World` is what Nix consumes. The world
//! is *complete*: every config leaf and home file is enumerated here, so the
//! Nix side never discovers anything — it interprets exactly what it is handed.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Schema version of `world.json`. Bump on breaking change.
pub const WORLD_VERSION: u32 = 0;

// ---------------------------------------------------------------------------
// Manifest: clusters/<name>.toml, exactly as written.

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub hosts: BTreeMap<String, ManifestHost>,
}

#[derive(Debug, Deserialize)]
pub struct ManifestHost {
    /// Machine-class profile name: `hardware/<name>.nix` in the data repo.
    pub hardware: String,
    /// Feature paths under `features/`, e.g. `dev` or `users/dyl`.
    /// `base` and `identity-ssh` are never listed: membership is the
    /// baseline, and SSH is injected plumbing.
    pub features: Vec<String>,
    /// Per-feature argument tables: `[hosts.<h>.<feature>]`. Captured by
    /// flatten, so validation must check every key names a declared feature.
    #[serde(flatten)]
    pub settings: BTreeMap<String, toml::Value>,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Manifest = toml::from_str(text).context("parsing cluster manifest")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Invariants that TOML's shape can't express.
    fn validate(&self) -> Result<()> {
        if self.hosts.is_empty() {
            bail!("cluster declares no hosts");
        }
        for (host, decl) in &self.hosts {
            let hw = &decl.hardware;
            let hw_valid = !hw.is_empty()
                && hw
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !hw_valid {
                bail!("host `{host}`: hardware `{hw}` is not a valid profile name");
            }
            for f in &decl.features {
                let valid = !f.is_empty()
                    && f.split('/').all(|seg| {
                        !seg.is_empty()
                            && seg
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    });
                if !valid {
                    bail!("host `{host}`: feature `{f}` is not a valid feature path");
                }
            }
            for key in decl.settings.keys() {
                if !decl.features.iter().any(|f| f == key) {
                    bail!(
                        "host `{host}`: settings table `[hosts.{host}.{key}]` \
                         names no declared feature (features: {:?})",
                        decl.features
                    );
                }
            }
            for forbidden in ["base", "runtime", "identity-ssh"] {
                if decl.features.iter().any(|f| f == forbidden) {
                    bail!(
                        "host `{host}`: `{forbidden}` must not be declared — \
                         it is implied (see clusters/*.toml header)"
                    );
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Bootstrap: clusters/<name>.bootstrap.toml — transport plumbing, quarantined.

/// SSH deploy targets, one per host — rung (a) of the transport ladder,
/// kept out of the manifest and the world so addresses never become part
/// of the cluster's shape. The file dies when mesh-native deploy lands.
/// `local` names the machine palm runs on.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bootstrap {
    #[serde(default)]
    pub targets: BTreeMap<String, String>,
}

impl Bootstrap {
    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).context("parsing bootstrap targets")
    }

    /// Every target names a declared host; `local` only fits a member —
    /// the operator's machine cannot kexec itself into an installer.
    pub fn validate(&self, world: &World) -> Result<()> {
        for (host, target) in &self.targets {
            let Some(declared) = world.hosts.get(host) else {
                bail!(
                    "bootstrap target `{host}` names no host in cluster `{}`",
                    world.cluster
                );
            };
            if target == "local" && declared.system.is_none() {
                bail!(
                    "host `{host}` is fresh but targeted `local` — bootstrap needs a remote target"
                );
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// World: world.json, fully explicit, the only thing Nix reads.

#[derive(Debug, Serialize, Deserialize)]
pub struct World {
    pub version: u32,
    pub cluster: String,
    /// URL of the cluster's relay, derived from the `relay` feature's
    /// settings on whichever host declares it. None until a relay exists.
    pub relay_url: Option<String>,
    pub hosts: BTreeMap<String, WorldHost>,
}

/// One file placed into a user's home: `src` is repo-relative, `dst` is
/// relative to the user's home directory.
#[derive(Debug, Serialize, Deserialize)]
pub struct HomeFile {
    pub src: String,
    pub dst: String,
}

/// An account on a host, declared by a `users/<name>` feature whose
/// `default.nix` carries `user = {…}`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Account {
    pub name: String,
    /// Repo-relative path of the account leaf.
    pub leaf: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorldHost {
    /// From `hosts/<h>/facter.json` — the observed hardware truth.
    /// `None` means the host is fresh: declared and deployable-to, with no
    /// hardware report observed yet.
    pub system: Option<String>,
    /// The complete feature list: manifest features plus the injected ssh
    /// transport feature. The interpreter receives this list verbatim.
    pub features: Vec<String>,
    /// Accounts declared by this host's `users/<name>` features.
    pub accounts: Vec<Account>,
    pub settings: serde_json::Map<String, serde_json::Value>,
    /// The host's iroh public key, from `hosts/<h>/id.pub` when present.
    pub endpoint: Option<String>,
    /// Every config leaf, in merge order (hardware record first, then
    /// features in declared order). Repo-relative paths.
    pub leaves: Vec<String>,
    /// user → files placed in that user's home (feature homes apply to all
    /// human users; a user's own `users/<u>/home` applies to them alone).
    pub homes: BTreeMap<String, Vec<HomeFile>>,
}

impl World {
    /// Stable, diff-friendly rendering; world.json is committed.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self).context("serializing world")? + "\n")
    }

    pub fn parse(text: &str) -> Result<Self> {
        let world: World = serde_json::from_str(text).context("parsing world.json")?;
        if world.version != WORLD_VERSION {
            bail!(
                "world.json is version {} but this palm speaks {} — regenerate it",
                world.version,
                WORLD_VERSION
            );
        }
        Ok(world)
    }
}
