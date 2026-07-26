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
                // the product report lines these up in a column.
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
    /// An app's name — the same grammar as a host's, its own meaning.
    AppName,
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
    /// `[apps.<name>]` — apps placed onto hosts. Empty when the cluster
    /// declares none.
    #[serde(default)]
    pub apps: BTreeMap<AppName, ManifestApp>,
}

/// `[apps.<name>]` — one app placed onto hosts: a flake ref and the hosts it
/// lands on.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestApp {
    /// A flake ref, e.g. `github:012-dev/collector`. Non-empty, no spaces.
    pub source: String,
    /// The hosts this app is placed on; every entry must be a declared host.
    pub hosts: Vec<HostName>,
}

/// `[cluster]` — what holds for the whole cluster: the shared featureset,
/// the two service tables, the relay, and the cloud members' shared facts.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterDefaults {
    /// Features every host carries (e.g. `nix`, `network`). Resolution
    /// prepends these to each host's declared features and validates them
    /// against the repo like any other feature.
    #[serde(default)]
    pub features: Vec<FeaturePath>,
    /// `[cluster.services]` — what the cluster is. Compose injects each
    /// service onto its hosts; nothing here is declarable as a feature.
    #[serde(default)]
    pub services: Services,
    /// `[cluster.app-services]` — what apps consume; each entry backs a
    /// world import.
    #[serde(default, rename = "app-services")]
    pub app_services: AppServices,
    /// Where the mesh homes when no direct path exists. `"default"` leans on
    /// n0's public relays; a table declares our own machine — substrate below
    /// the mesh, belonging to the cluster, not to any host.
    pub relay: Option<Relay>,
    /// What every cloud member shares. Required when any host is placed in
    /// the cloud.
    pub cloud: Option<CloudDefaults>,
}

impl ClusterDefaults {
    /// Each declared service: its grammar name, its hosts, and whether it may
    /// name more than one host today. The grammar is plural everywhere; a
    /// service that cannot yet be plural refuses at parse, so the manifest
    /// crosses the distributed transition without changing.
    fn declared(&self) -> impl Iterator<Item = (&'static str, &[HostName], bool)> {
        [
            ("log", self.services.log.as_ref().map(|s| &s.hosts), false),
            (
                "builder",
                self.services.builder.as_ref().map(|b| &b.hosts),
                false,
            ),
            (
                "object",
                self.services.object.as_ref().map(|o| &o.hosts),
                true,
            ),
            (
                "database",
                self.app_services.database.as_ref().map(|d| &d.hosts),
                false,
            ),
        ]
        .into_iter()
        .filter_map(|(name, hosts, plural)| hosts.map(|h| (name, h.as_slice(), plural)))
    }

    /// The log's broker host. Validation holds every non-plural service to
    /// one host, so `first` is the whole list.
    pub fn log(&self) -> Option<&HostName> {
        self.services.log.as_ref().and_then(|s| s.hosts.first())
    }

    /// The database host, under the same one-host rule.
    pub fn database(&self) -> Option<&HostName> {
        self.app_services
            .database
            .as_ref()
            .and_then(|d| d.hosts.first())
    }

    /// The builder host, under the same one-host rule.
    pub fn builder(&self) -> Option<&HostName> {
        self.services.builder.as_ref().and_then(|b| b.hosts.first())
    }
}

#[derive(Debug, Deserialize)]
pub struct ManifestHost {
    /// Declared, not observed — known at the moment of action.
    pub system: System,
    /// Where this host lives.
    pub placement: Placement,
    /// The machine to provision. Present for cloud placement, absent for
    /// every other.
    #[serde(default)]
    pub cloud: Option<CloudDecl>,
    /// Feature paths under `features/`, e.g. `dev` or `users/dyl`. The
    /// cluster features (`[cluster] features`) are prepended at resolve time
    /// and must not be repeated here.
    pub features: Vec<FeaturePath>,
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

/// The `relay` declaration: one word for a borrowed relay, a table for an
/// owned one.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Relay {
    /// `relay = "default"` — n0's public relays.
    Named(String),
    /// `[cluster.relay]` — our own machine.
    Owned(RelayDecl),
}

/// `[cluster.relay]` — the mesh's pre-mesh rendezvous. Not a host: no
/// identity, no features, no deploys — substrate, composed by `relayImage`
/// and converged by machine replacement. This table declares its existence;
/// the cloud renderer makes it so.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayDecl {
    /// The relay's fully-qualified domain — its A record and ACME hostname.
    pub domain: String,
    /// The ACME contact email — iroh-relay's LetsEncrypt integration refuses
    /// to run without one. Defaults to `admin@<domain>`.
    pub contact: Option<String>,
    pub size: String,
    pub region: String,
    /// URL of a published `relayImage` build — the machine's whole content.
    pub image: String,
}

impl RelayDecl {
    /// The ACME contact: declared, or the domain's own admin address.
    pub fn contact(&self) -> String {
        self.contact
            .clone()
            .unwrap_or_else(|| format!("admin@{}", self.domain))
    }
}

/// Where a host lives. Determines how it is born, how its disk is described,
/// and whether it converges a closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Placement {
    /// A machine whose disk we write. Composes a pool from the disk recipe
    /// and resolves a persist set.
    Metal,
    /// A machine a provider supplies, described by `[hosts.<h>.cloud]`. Its
    /// disk is stateful: every path persists and no persist set is resolved.
    Cloud,
    /// A device running apps under wasmtime. Holds no closure, no generation
    /// and no pool; apps are exchanged at runtime.
    Embedded,
}

/// `[hosts.<h>.cloud]` — the machine to provision for a cloud host, stated in
/// the provider's own vocabulary. The renderer maps it onto a resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudDecl {
    /// Which provider supplies the machine.
    pub provider: String,
    pub size: String,
    pub region: String,
}

/// `[cluster.cloud]` — the cloud members' shared facts.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudDefaults {
    /// URL of the published generic image every cloud member boots from.
    /// No identity, no cluster facts — what a host is arrives on its medium.
    pub image: String,
}

/// `[cluster.services]` — what the cluster is. Every service names its hosts
/// in the one shape; services with knobs extend it, none escape it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Services {
    /// The log's broker. Absent: no broker, no tunnels.
    pub log: Option<ServiceDecl>,
    /// The builder — turns locks into signed closures, with the knobs its
    /// builds run under. Absent: whatever host palm runs on builds, the
    /// degenerate case.
    pub builder: Option<BuilderDecl>,
    /// The object store's durable holders.
    pub object: Option<ObjectDecl>,
}

/// `[cluster.app-services]` — what apps consume. An absent entry backs
/// nothing; `palm check` holds app demands against this table.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppServices {
    /// postgres, bound to loopback on its host.
    pub database: Option<ServiceDecl>,
}

/// The one service shape: the hosts that hold it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceDecl {
    pub hosts: Vec<HostName>,
}

/// `builder = { hosts, jobs, cores, memory }` — carried into the lock
/// verbatim: one shape, defaults in one place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuilderDecl {
    pub hosts: Vec<HostName>,
    /// nix `--max-jobs`: concurrent derivations. Default 2 bounds rustc on the
    /// smallest member.
    #[serde(default = "default_jobs")]
    pub jobs: u32,
    /// nix `--cores`: cores per derivation. Default 0 gives each job the
    /// whole machine.
    #[serde(default = "default_cores")]
    pub cores: u32,
    /// The member unit's memory ceiling on builder hosts, in systemd size
    /// syntax (e.g. `"6G"`), passed through verbatim as `MemoryMax`.
    /// Absent: no cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

pub(crate) fn default_jobs() -> u32 {
    2
}

pub(crate) fn default_cores() -> u32 {
    0
}

/// `object = { hosts, grace-days }` — the durable holders and the days a
/// tombstoned object lingers before collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct ObjectDecl {
    pub hosts: Vec<HostName>,
    #[serde(default = "default_grace_days")]
    pub grace_days: u32,
}

/// The grace window's one number: `grace-days`' default here, and every
/// member's window when no object service is declared.
pub const DEFAULT_GRACE_DAYS: u32 = 7;

fn default_grace_days() -> u32 {
    DEFAULT_GRACE_DAYS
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
        // `cloud` is grammar, not a feature name — `[hosts.<h>.cloud]` parses
        // as the cloud table, so a feature by that name could never receive
        // settings.
        if self.cluster.features.iter().any(|f| f.as_str() == "cloud") {
            bail!("`cloud` is not a feature name — [hosts.<h>.cloud] declares a cloud member");
        }
        for (service, hosts, plural) in self.cluster.declared() {
            if hosts.is_empty() {
                bail!("service `{service}` names no host");
            }
            if !plural && hosts.len() > 1 {
                bail!("multiple hosts for {service}: not implemented");
            }
            if let Some(dup) = first_duplicate(hosts.iter().map(|h| h.as_str())) {
                bail!("service `{service}` names `{dup}` twice");
            }
            for host in hosts {
                if !self.hosts.contains_key(host.as_str()) {
                    bail!("cluster names {service} host `{host}` but declares no such host");
                }
            }
        }
        if let Some(builder) = &self.cluster.services.builder
            && let Some(memory) = &builder.memory
            && memory.trim().is_empty()
        {
            bail!("builder memory is empty — declare a systemd size (e.g. \"6G\") or drop the key");
        }
        if let Some(Relay::Named(name)) = &self.cluster.relay
            && name != "default"
        {
            bail!("relay = \"{name}\" — the one named relay set is \"default\" (n0's)");
        }
        // The relay is substrate, never a member; the name is reserved so no
        // host can shadow it.
        if self.hosts.contains_key("relay") {
            bail!("`relay` is not a host name — the relay is substrate, declared under [cluster]");
        }
        if self.cluster.cloud.is_some()
            && !self.hosts.values().any(|h| h.placement == Placement::Cloud)
        {
            bail!("[cluster.cloud] names an image but no host declares placement = \"cloud\"");
        }
        for (app, decl) in &self.apps {
            if decl.source.trim().is_empty() {
                bail!("app `{app}`: source is empty — name a flake ref");
            }
            if decl.source.split_whitespace().count() > 1 {
                bail!("app `{app}`: source `{}` has spaces", decl.source);
            }
            for host in &decl.hosts {
                if !self.hosts.contains_key(host.as_str()) {
                    bail!("app `{app}` names host `{host}` but declares no such host");
                }
            }
        }
        for (host, decl) in &self.hosts {
            if let Some(dup) = first_duplicate(decl.features.iter().map(|f| f.as_str())) {
                bail!("host `{host}`: feature `{dup}` is listed twice");
            }
            if decl.features.iter().any(|f| f.as_str() == "cloud") {
                bail!("`cloud` is not a feature name — [hosts.<h>.cloud] declares a cloud member");
            }
            // A cloud table accompanies cloud placement and no other.
            match decl.placement {
                Placement::Cloud => {
                    if decl.cloud.is_none() {
                        bail!(
                            "host `{host}` is placed in the cloud but declares no \
                             [hosts.{host}.cloud] — nothing names the machine to make"
                        );
                    }
                    if self.cluster.cloud.is_none() {
                        bail!(
                            "host `{host}` is placed in the cloud but [cluster.cloud] names no image"
                        );
                    }
                    // Persist has one meaning: what outlives the tmpfs root. A
                    // cloud member's disk is stateful — every path persists by
                    // construction, so the list has nothing to mean.
                    if !decl.persist.is_empty() {
                        bail!(
                            "host `{host}`: persist is a metal fact — a cloud member's \
                             disk is stateful, every path persists"
                        );
                    }
                }
                Placement::Metal | Placement::Embedded => {
                    if decl.cloud.is_some() {
                        bail!(
                            "host `{host}`: [hosts.{host}.cloud] declares a machine to \
                             provision, but `{}` hosts are found, not made",
                            match decl.placement {
                                Placement::Embedded => "embedded",
                                _ => "metal",
                            }
                        );
                    }
                }
            }
            // An embedded host has no pool to persist onto.
            if decl.placement == Placement::Embedded && !decl.persist.is_empty() {
                bail!(
                    "host `{host}`: persist names paths on a pool, and an embedded \
                     host has none — it holds no closure to converge"
                );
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

#[cfg(test)]
mod tests {
    use super::{Manifest, Placement};

    #[test]
    fn a_cloud_member_parses() {
        let m = Manifest::parse(
            r#"
            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"
            [hosts.worker]
            system = "x86_64-linux"
            placement = "cloud"
            features = []
            [hosts.worker.cloud]
            provider = "digitalocean"
            size = "s-1vcpu-2gb"
            region = "syd1"
            "#,
        )
        .unwrap();
        assert_eq!(m.hosts["worker"].placement, Placement::Cloud);
        let cloud = m.hosts["worker"].cloud.as_ref().unwrap();
        assert_eq!(cloud.provider, "digitalocean");
        assert_eq!(cloud.size, "s-1vcpu-2gb");
        assert_eq!(cloud.region, "syd1");
        assert_eq!(
            m.cluster.cloud.unwrap().image,
            "https://example.com/member-v1.qcow2.gz"
        );
    }

    #[test]
    fn a_cloud_member_requires_the_cluster_image() {
        let err = Manifest::parse(
            r#"
            [hosts.worker]
            system = "x86_64-linux"
            placement = "cloud"
            features = []
            [hosts.worker.cloud]
            provider = "digitalocean"
            size = "s-1vcpu-2gb"
            region = "syd1"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("names no image"), "{err}");
    }

    #[test]
    fn persist_is_a_metal_fact() {
        let err = Manifest::parse(
            r#"
            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"
            [hosts.worker]
            system = "x86_64-linux"
            placement = "cloud"
            features = []
            persist = ["/var/lib/thing"]
            [hosts.worker.cloud]
            provider = "digitalocean"
            size = "s-1vcpu-2gb"
            region = "syd1"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("persist is a metal fact"), "{err}");
    }

    // `cloud` is the reserved word: `[hosts.<h>.cloud]` parses as the cloud
    // table, so a feature by that name could never take settings.
    #[test]
    fn cloud_is_not_a_feature_name() {
        let err = Manifest::parse(
            r#"
            [hosts.worker]
            system = "x86_64-linux"
            placement = "metal"
            features = ["cloud"]
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("not a feature name"), "{err}");
    }

    #[test]
    fn a_dead_cluster_image_is_refused() {
        let err = Manifest::parse(
            r#"
            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"
            [hosts.worker]
            system = "x86_64-linux"
            placement = "metal"
            features = []
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("no host declares"), "{err}");
    }

    #[test]
    fn services_share_one_shape() {
        let m = Manifest::parse(
            r#"
            [cluster.services]
            log = { hosts = ["a"] }
            builder = { hosts = ["a"], jobs = 2, cores = 4 }
            object = { hosts = ["a", "b"], grace-days = 30 }
            [cluster.app-services]
            database = { hosts = ["a"] }
            [hosts.a]
            system = "aarch64-linux"
            placement = "metal"
            features = []
            [hosts.b]
            system = "x86_64-linux"
            placement = "metal"
            features = []
            "#,
        )
        .unwrap();
        assert_eq!(m.cluster.log().map(|h| h.as_str()), Some("a"));
        assert_eq!(m.cluster.database().map(|h| h.as_str()), Some("a"));
        let object = m.cluster.services.object.as_ref().unwrap();
        assert_eq!(object.hosts.len(), 2);
        assert_eq!(object.grace_days, 30);
    }

    #[test]
    fn the_builder_table_carries_memory() {
        let m = Manifest::parse(
            r#"
            [cluster.services]
            builder = { hosts = ["a"], memory = "6G" }
            [hosts.a]
            system = "x86_64-linux"
            placement = "metal"
            features = []
            "#,
        )
        .unwrap();
        let builder = m.cluster.services.builder.as_ref().unwrap();
        assert_eq!(builder.memory.as_deref(), Some("6G"));

        let err = Manifest::parse(
            r#"
            [cluster.services]
            builder = { hosts = ["a"], memory = " " }
            [hosts.a]
            system = "x86_64-linux"
            placement = "metal"
            features = []
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("builder memory is empty"), "{err}");
    }

    #[test]
    fn a_singular_service_refuses_plurality() {
        let err = Manifest::parse(
            r#"
            [cluster.services]
            log = { hosts = ["a", "b"] }
            [hosts.a]
            system = "aarch64-linux"
            placement = "metal"
            features = []
            [hosts.b]
            system = "x86_64-linux"
            placement = "metal"
            features = []
            "#,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("multiple hosts for log: not implemented"),
            "{err}"
        );
    }

    #[test]
    fn a_service_names_at_least_one_host() {
        let err = Manifest::parse(
            r#"
            [cluster.services]
            log = { hosts = [] }
            [hosts.a]
            system = "aarch64-linux"
            placement = "metal"
            features = []
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("names no host"), "{err}");
    }

    #[test]
    fn the_singular_string_sugar_is_gone() {
        assert!(
            Manifest::parse(
                r#"
                [cluster.services]
                log = "a"
                [hosts.a]
                system = "aarch64-linux"
                placement = "metal"
                features = []
                "#,
            )
            .is_err()
        );
    }

    #[test]
    fn the_cloud_table_takes_no_stray_keys() {
        assert!(
            Manifest::parse(
                r#"
                [cluster.cloud]
                image = "https://example.com/member-v1.qcow2.gz"
                [hosts.worker]
                system = "x86_64-linux"
                placement = "cloud"
                features = []
                [hosts.worker.cloud]
                provider = "digitalocean"
                size = "s-1vcpu-2gb"
                region = "syd1"
                provider = "aws"
                "#,
            )
            .is_err()
        );
    }
}
