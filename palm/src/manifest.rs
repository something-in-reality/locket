//! The manifest: `clusters/<c>/cluster.toml`, exactly as written — the
//! declaration grammar. `Manifest` and its name types parse and validate what
//! a human declares; `resolve` projects it into the lock.

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Validated string newtypes: parse, don't validate. A value that exists is one
// that fits its grammar — the constraint lives in the type, checked at
// deserialization. Names, the tree subpaths, and the lock's store path and
// hash (`lock.rs`) all ride this one macro.

fn lower_kebab(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

macro_rules! name_type {
    ($(#[$doc:meta])* $name:ident, $check:expr, $grammar:literal) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl TryFrom<String> for $name {
            type Error = anyhow::Error;
            fn try_from(s: String) -> Result<Self> {
                #[allow(clippy::redundant_closure_call)]
                if ($check)(&s) {
                    Ok(Self(s))
                } else {
                    bail!("`{s}` is not a valid {} ({})", stringify!($name), $grammar);
                }
            }
        }

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                // `pad`, not `write_str`, so width and alignment flags apply —
                // the deploy report lines these up in a column.
                f.pad(&self.0)
            }
        }

        // `Ord` derives from the inner `String`, which orders as its `str`,
        // so borrowing as `str` keeps map lookups consistent — a
        // `BTreeMap<$name, _>` can be indexed by `&str` without allocating.
        impl std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
    };
}
pub(crate) use name_type;

name_type!(
    /// A host's roster name.
    HostName,
    lower_kebab,
    "^[a-z0-9-]+$"
);

name_type!(
    /// A feature path under `features/`, e.g. `dev` or `users/dyl`.
    FeaturePath,
    |s: &str| s.split('/').all(lower_kebab),
    "^[a-z0-9-]+(/[a-z0-9-]+)*$"
);

name_type!(
    /// A tree-relative path into the pinned feature tree, e.g.
    /// `features/security/default.nix`. Relative and `..`-free by construction,
    /// so it can only ever name a file *within* the pin compose dereferences.
    Subpath,
    |s: &str| {
        !s.is_empty()
            && !s.starts_with('/')
            && s.split('/').all(|c| !c.is_empty() && c != "..")
    },
    "a relative path with no `..` segments"
);

/// The nix system double a host's closure is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum System {
    #[serde(rename = "x86_64-linux")]
    X86_64Linux,
    #[serde(rename = "aarch64-linux")]
    Aarch64Linux,
}

impl System {
    pub fn as_str(self) -> &'static str {
        match self {
            System::X86_64Linux => "x86_64-linux",
            System::Aarch64Linux => "aarch64-linux",
        }
    }
}

/// The platform module compose applies: the metal disk rule and boot
/// contract, or the cloud provider's image contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Metal,
    Digitalocean,
}

/// A metal host's disk layout. `Pool` is the layout — ESP + one pool, tmpfs
/// root; `Flat` marks hosts born before it and dies when the last is reborn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    Pool,
    Flat,
}

// ---------------------------------------------------------------------------
// Manifest: clusters/<name>/cluster.toml, exactly as written.

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Cluster-wide policy. The shared featureset lives here as data, not
    /// as names hardcoded in palm — palm injects no feature of its own.
    #[serde(default)]
    pub cluster: ClusterDefaults,
    pub hosts: BTreeMap<HostName, ManifestHost>,
}

/// `[cluster]` — what holds for the whole cluster: the shared featureset and
/// the organs. An organ is a one-per-cluster role a key names onto exactly
/// one host by construction; compose injects its service there, and nothing
/// is ever declared as a feature.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterDefaults {
    /// Features every host carries (e.g. `nix`, `network`). Resolution
    /// prepends these to each host's declared features and validates them
    /// against the repo like any other feature.
    #[serde(default)]
    pub features: Vec<FeaturePath>,
    /// The log's broker. Absent: no broker, no tunnels.
    pub log: Option<HostName>,
    /// The nix cache. Absent: hosts substitute from public caches only.
    pub cache: Option<HostName>,
    /// The builder — turns locks into signed closures. Absent: whatever host
    /// palm runs on builds, the degenerate case.
    pub builder: Option<HostName>,
    /// Hosts that carry the palm tool — the cluster's operator hosts.
    #[serde(default)]
    pub palm: Vec<HostName>,
    /// The operator's public ssh key — cloud providers require a registered
    /// key to create a machine. Bootstrap-only: steady-state access rides the
    /// mesh.
    pub operator_key: Option<String>,
}

impl ClusterDefaults {
    /// The organs, each with its grammar name — one place to validate and
    /// one place a future organ is added.
    pub fn organs(&self) -> impl Iterator<Item = (&'static str, &HostName)> {
        [
            ("log", self.log.as_ref()),
            ("cache", self.cache.as_ref()),
            ("builder", self.builder.as_ref()),
        ]
        .into_iter()
        .filter_map(|(name, host)| host.map(|h| (name, h)))
    }
}

#[derive(Debug, Deserialize)]
pub struct ManifestHost {
    /// Declared, not observed — known at the moment of action.
    pub system: System,
    /// Feature paths under `features/`, e.g. `dev` or `users/dyl`. The
    /// cluster features (`[cluster] features`) are prepended at resolve time
    /// and must not be repeated here.
    pub features: Vec<FeaturePath>,
    /// The machine's existence as a cloud resource, when a provider owns
    /// it. Rendered to OpenTofu by palm; absent for physical hardware.
    pub cloud: Option<CloudDecl>,
    /// Declared only as `"flat"` on hosts born before the pool recipe.
    #[serde(default)]
    pub layout: Layout,
    /// Absolute paths that survive a reboot on a pool host, beyond the
    /// recipe's base set (e.g. `/home/dyl`). Ownership is derived, not
    /// declared: a path under a declared user's home belongs to that user.
    #[serde(default)]
    pub persist: Vec<String>,
    /// Per-feature argument tables: `[hosts.<h>.<feature>]`. Captured by
    /// flatten, so validation must check every key names a declared feature.
    #[serde(flatten)]
    pub settings: BTreeMap<String, toml::Value>,
}

/// `[hosts.<h>.cloud]` — what must exist before an OS can: the machine
/// itself, sized and placed. The image is not declared here; the seed image
/// is fixed, the provider only guarantees a reachable fresh box.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudDecl {
    /// Provider name; `digitalocean` is the one rendered today.
    pub provider: String,
    pub size: String,
    pub region: String,
}

/// The `relay` feature's settings (`[hosts.<h>.relay]`): the cluster's relay
/// lives on whichever host declares it. One typed shape, parsed from the
/// untyped settings table once — resolve reads the relay URL from it and
/// cloud reads the DNS record, neither poking raw string keys (other keys,
/// e.g. `contact`, are the feature's own and ignored here).
#[derive(Debug, Deserialize)]
pub struct RelaySettings {
    /// The relay's fully-qualified domain, e.g. `relay.012.dev`.
    pub domain: String,
    // No `deny_unknown_fields`: the [relay] table also carries the feature's
    // own keys (contact, …) that this view does not model and must ignore.
}

impl ManifestHost {
    /// The platform the cloud declaration implies; metal when there is none.
    /// A provider palm cannot render is refused at read time.
    pub fn platform(&self) -> Result<Platform> {
        match self.cloud.as_ref().map(|c| c.provider.as_str()) {
            None => Ok(Platform::Metal),
            Some("digitalocean") => Ok(Platform::Digitalocean),
            Some(other) => bail!("unknown cloud provider `{other}`"),
        }
    }

    /// The relay this host declares, if any, parsed from its settings. A
    /// malformed `[relay]` table is a read-time error, not a silent skip.
    pub fn relay(&self) -> Result<Option<RelaySettings>> {
        self.settings
            .get("relay")
            .map(|v| RelaySettings::deserialize(v.clone()))
            .transpose()
            .context("parsing the [relay] settings table")
    }
}

/// The first name that appears twice — a repeated feature would double-place
/// every module and home file it carries, so it is refused at read time.
fn first_duplicate<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = std::collections::BTreeSet::new();
    names.into_iter().find(|name| !seen.insert(*name))
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Manifest = toml::from_str(text).context("parsing cluster manifest")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Invariants the types can't express alone: relations between fields.
    /// Name grammars live in the name types and are enforced at parse.
    fn validate(&self) -> Result<()> {
        if self.hosts.is_empty() {
            bail!("cluster declares no hosts");
        }
        if let Some(dup) = first_duplicate(self.cluster.features.iter().map(|f| f.as_str())) {
            bail!("cluster features list `{dup}` twice");
        }
        for (organ, host) in self.cluster.organs() {
            if !self.hosts.contains_key(host.as_str()) {
                bail!("cluster names {organ} host `{host}` but declares no such host");
            }
        }
        if let Some(dup) = first_duplicate(self.cluster.palm.iter().map(|h| h.as_str())) {
            bail!("cluster palm list names `{dup}` twice");
        }
        for host in &self.cluster.palm {
            if !self.hosts.contains_key(host.as_str()) {
                bail!("cluster names palm host `{host}` but declares no such host");
            }
        }
        for (host, decl) in &self.hosts {
            if let Some(dup) = first_duplicate(decl.features.iter().map(|f| f.as_str())) {
                bail!("host `{host}`: feature `{dup}` is listed twice");
            }
            for p in &decl.persist {
                if !p.starts_with('/') {
                    bail!("host `{host}`: persist path `{p}` is not absolute");
                }
            }
            for key in decl.settings.keys() {
                if !decl.features.iter().any(|f| f.as_str() == key) {
                    bail!(
                        "host `{host}`: settings table `[hosts.{host}.{key}]` \
                         names no declared feature (features: {:?})",
                        decl.features
                    );
                }
            }
            for f in &decl.features {
                if self.cluster.features.contains(f) {
                    bail!(
                        "host `{host}`: `{f}` is in the cluster features — \
                         drop it from this host's features"
                    );
                }
            }
        }
        Ok(())
    }
}
