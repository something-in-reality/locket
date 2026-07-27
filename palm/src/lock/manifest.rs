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

/// A machine architecture, as a host declares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Architecture {
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "aarch64")]
    Aarch64,
}

impl Architecture {
    /// Every architecture, so a reader over the set cannot miss one.
    pub const ALL: [Architecture; 2] = [Architecture::X86_64, Architecture::Aarch64];

    /// The word a host declares — and the word `palm image` takes.
    pub fn as_str(self) -> &'static str {
        match self {
            Architecture::X86_64 => "x86_64",
            Architecture::Aarch64 => "aarch64",
        }
    }
}

/// The nix system double a host's closure is built for. Derived from the
/// declared architecture, never written down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum System {
    #[serde(rename = "x86_64-linux")]
    X86_64Linux,
    #[serde(rename = "aarch64-linux")]
    Aarch64Linux,
}

impl System {
    /// The double a `[nixos.hosts]` entry builds for: its architecture on
    /// Linux, the one kernel a closure is composed against.
    pub fn linux(arch: Architecture) -> Self {
        match arch {
            Architecture::X86_64 => System::X86_64Linux,
            Architecture::Aarch64 => System::Aarch64Linux,
        }
    }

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
    /// Cluster-wide policy, whatever a host runs.
    #[serde(default)]
    pub cluster: ClusterDefaults,
    /// `[nixos]` — the NixOS vocabulary and the hosts that speak it.
    #[serde(default)]
    pub nixos: Nixos,
    /// `[runtime]` — hosts that hold no closure.
    #[serde(default)]
    pub runtime: Runtime,
    /// `[apps.<name>]` — apps placed onto hosts. Empty when the cluster
    /// declares none.
    #[serde(default)]
    pub apps: BTreeMap<AppName, ManifestApp>,
}

/// `[nixos]` — what every NixOS host shares, and the hosts themselves. A
/// closure, a feature set and a persist set are meaningful only here, so
/// nothing else in the grammar can spell them.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nixos {
    /// Features every NixOS host carries (e.g. `base`, `ssh`). Resolution
    /// prepends these to each host's declared features and validates them
    /// against the repo like any other feature.
    #[serde(default)]
    pub features: Vec<FeaturePath>,
    /// `[nixos.hosts.<name>]` — the hosts that hold a closure.
    #[serde(default)]
    pub hosts: BTreeMap<HostName, ManifestHost>,
}

/// `[runtime]` — hosts running a bare runtime: no closure, no generation, no
/// pool; apps are exchanged at runtime. Declarable, not yet resolvable.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    /// `[runtime.hosts.<name>]`. The entry's own shape is undesigned, so the
    /// grammar admits any table and resolution refuses the cluster.
    #[serde(default)]
    pub hosts: BTreeMap<HostName, toml::Table>,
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

/// `[cluster]` — what holds for the whole cluster: the two service tables,
/// the relay, and the cloud members' shared facts.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterDefaults {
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
    pub architecture: Architecture,
    /// How this host comes into existence.
    pub placement: Placement,
    /// Feature paths under `features/`, e.g. `dev` or `users/dyl`. The shared
    /// features (`[nixos] features`) are prepended at resolve time and must
    /// not be repeated here.
    pub features: Vec<FeaturePath>,
    /// Absolute paths that survive a reboot, beyond the machine story's base
    /// set (e.g. `/home/dyl`). Ownership is derived, not declared: a path
    /// under a declared user's home belongs to that user.
    #[serde(default)]
    pub persist: Vec<String>,
    /// Per-feature argument tables: `[nixos.hosts.<h>.<feature>]`. Captured by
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

/// How a host comes into existence: you provide the machine, or a provider
/// creates it. Its disk story follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// `placement = "metal"` — a machine whose disk we write.
    Metal,
    /// `placement = { cloud = "<provider>", … }` — a machine the provider
    /// makes, on the disk layout its image carries.
    Cloud(CloudDecl),
}

impl Placement {
    /// The machine to provision, for a host a provider creates.
    pub fn cloud(&self) -> Option<&CloudDecl> {
        match self {
            Placement::Cloud(decl) => Some(decl),
            Placement::Metal => None,
        }
    }
}

/// The one bare placement word.
const METAL: &str = "metal";

impl Serialize for Placement {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Placement::Metal => s.serialize_str(METAL),
            Placement::Cloud(decl) => decl.serialize(s),
        }
    }
}

/// Dispatched on the shape written, never by trying variants in turn: a
/// table's own field errors are the operator's, and an untagged enum would
/// swallow every one of them.
impl<'de> Deserialize<'de> for Placement {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Shape;

        impl<'de> serde::de::Visitor<'de> for Shape {
            type Value = Placement;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "\"{METAL}\" or a cloud table")
            }

            fn visit_str<E: serde::de::Error>(self, word: &str) -> Result<Placement, E> {
                if word == METAL {
                    return Ok(Placement::Metal);
                }
                Err(E::custom(format!(
                    "placement = \"{word}\" — the one bare placement is \"{METAL}\"; \
                     a host that holds no closure is declared under [runtime.hosts]"
                )))
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Placement, M::Error> {
                CloudDecl::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(Placement::Cloud)
            }
        }

        d.deserialize_any(Shape)
    }
}

/// Who makes the machine. One variant: the provider is the discriminator, so
/// a name outside this set has no renderer and no hardware module — it is
/// refused at parse rather than silently rendered as another provider's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Provider {
    #[serde(rename = "digital-ocean")]
    DigitalOcean,
}

/// `placement = { cloud = "<provider>", size, region }` — the machine to
/// provision, stated in the provider's own vocabulary. The renderer maps it
/// onto a resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudDecl {
    /// Which provider makes the machine — the key that discriminates a cloud
    /// placement from a bare one.
    #[serde(rename = "cloud")]
    pub provider: Provider,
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

/// The cluster's cloud fleet: the image its members boot from and the hosts a
/// provider makes, read as one value.
pub struct Fleet<'a> {
    pub image: &'a str,
    pub members: Vec<(&'a HostName, &'a CloudDecl)>,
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

    /// The cloud fleet, or `None` when the cluster places no host in the
    /// cloud. `validate` holds the image and a cloud placement to a
    /// biconditional, so the two arrive together — a renderer reading this
    /// cannot meet a member without an image and has nothing left to refuse.
    pub fn fleet(&self) -> Option<Fleet<'_>> {
        let members: Vec<(&HostName, &CloudDecl)> = self
            .nixos
            .hosts
            .iter()
            .filter_map(|(host, decl)| decl.placement.cloud().map(|c| (host, c)))
            .collect();
        let image = self.cluster.cloud.as_ref()?;
        (!members.is_empty()).then(|| Fleet {
            image: &image.image,
            members,
        })
    }

    /// Invariants the types can't express alone: relations between fields.
    /// Name grammars live in the name types and are enforced at parse.
    fn validate(&self) -> Result<()> {
        if !self.runtime.hosts.is_empty() {
            bail!("runtime hosts: not implemented");
        }
        if !self.apps.is_empty() {
            bail!("apps: not implemented");
        }
        if self.nixos.hosts.is_empty() {
            bail!("cluster declares no hosts");
        }
        if let Some(dup) = first_duplicate(self.nixos.features.iter().map(|f| f.as_str())) {
            bail!("nixos features list `{dup}` twice");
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
                if !self.nixos.hosts.contains_key(host.as_str()) {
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
        if self.nixos.hosts.contains_key("relay") {
            bail!("`relay` is not a host name — the relay is substrate, declared under [cluster]");
        }
        // The image and a cloud member imply each other: neither fact means
        // anything without the other, and the renderer needs both.
        let placed = self
            .nixos
            .hosts
            .iter()
            .find(|(_, h)| h.placement.cloud().is_some())
            .map(|(name, _)| name);
        match (&self.cluster.cloud, placed) {
            (Some(_), None) => {
                bail!("[cluster.cloud] names an image but no host is placed in the cloud")
            }
            (None, Some(host)) => bail!(
                "host `{host}` is placed in the cloud but [cluster.cloud] names no member image"
            ),
            _ => {}
        }
        for (host, decl) in &self.nixos.hosts {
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
                        "host `{host}`: settings table `[nixos.hosts.{host}.{key}]` \
                         names no declared feature (features: {:?})",
                        decl.features
                    );
                }
            }
            for f in &decl.features {
                if self.nixos.features.contains(f) {
                    bail!(
                        "host `{host}`: `{f}` is in the nixos features — \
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
    use super::{Architecture, Manifest, Placement, Provider, System};

    /// One host of each placement, and nothing else the grammar needs.
    const BOTH_PLACEMENTS: &str = r#"
        [cluster.cloud]
        image = "https://example.com/member-v1.qcow2.gz"

        [nixos.hosts.here]
        placement = "metal"
        architecture = "aarch64"
        features = []

        [nixos.hosts.there]
        placement = { cloud = "digital-ocean", size = "s-2vcpu-4gb", region = "syd1" }
        architecture = "x86_64"
        features = []
    "#;

    #[test]
    fn both_placements_round_trip() {
        let m = Manifest::parse(BOTH_PLACEMENTS).unwrap();
        assert_eq!(m.nixos.hosts["here"].placement, Placement::Metal);
        let cloud = m.nixos.hosts["there"].placement.cloud().unwrap();
        assert_eq!(cloud.provider, Provider::DigitalOcean);
        assert_eq!(cloud.size, "s-2vcpu-4gb");
        assert_eq!(cloud.region, "syd1");

        // The lock states placement in the grammar's own spelling.
        let metal = serde_json::to_value(&m.nixos.hosts["here"].placement).unwrap();
        assert_eq!(metal, serde_json::json!("metal"));
        let there = serde_json::to_value(&m.nixos.hosts["there"].placement).unwrap();
        assert_eq!(
            there,
            serde_json::json!({
                "cloud": "digital-ocean",
                "size": "s-2vcpu-4gb",
                "region": "syd1",
            })
        );
    }

    /// TOML 1.1 admits newlines, comments and trailing commas inside an inline
    /// table, which is how the roster spells a host. A `toml` below
    /// spec-1.1.0 fails here rather than in production, where the manifest
    /// would simply stop parsing.
    #[test]
    fn a_multi_line_inline_host_is_the_table_header_form() {
        let inline = Manifest::parse(
            r#"
            [nixos]
            features = ["base"]

            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"

            [nixos.hosts]
            local-server = {
              placement    = "metal",
              architecture = "x86_64",
              features     = ["dev", "users/dyl"],
              persist      = ["/home/dyl"],
            }
            worker = {
              placement    = { cloud = "digital-ocean", size = "s-2vcpu-4gb", region = "syd1" },
              architecture = "aarch64",
              # The roster reserves `mac` here, commented, for UEFI HTTP boot.
              features     = ["dev"],
            }
            "#,
        )
        .unwrap();

        let headers = Manifest::parse(
            r#"
            [nixos]
            features = ["base"]

            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"

            [nixos.hosts.local-server]
            placement    = "metal"
            architecture = "x86_64"
            features     = ["dev", "users/dyl"]
            persist      = ["/home/dyl"]

            [nixos.hosts.worker]
            placement    = { cloud = "digital-ocean", size = "s-2vcpu-4gb", region = "syd1" }
            architecture = "aarch64"
            features     = ["dev"]
            "#,
        )
        .unwrap();

        assert_eq!(inline.nixos.hosts.len(), 2);
        // Derived `Debug` renders the whole tree, so one comparison covers
        // every field the two spellings could differ on.
        assert_eq!(format!("{inline:?}"), format!("{headers:?}"));
    }

    #[test]
    fn the_fleet_carries_its_image_with_its_members() {
        let m = Manifest::parse(BOTH_PLACEMENTS).unwrap();
        let fleet = m.fleet().unwrap();
        assert_eq!(fleet.image, "https://example.com/member-v1.qcow2.gz");
        assert_eq!(fleet.members.len(), 1);
        assert_eq!(fleet.members[0].0.as_str(), "there");

        let metal_only = Manifest::parse(
            r#"
            [nixos.hosts.here]
            placement = "metal"
            architecture = "aarch64"
            features = []
            "#,
        )
        .unwrap();
        assert!(metal_only.fleet().is_none());
    }

    #[test]
    fn architecture_derives_the_nix_double() {
        let m = Manifest::parse(BOTH_PLACEMENTS).unwrap();
        assert_eq!(m.nixos.hosts["here"].architecture, Architecture::Aarch64);
        assert_eq!(m.nixos.hosts["there"].architecture, Architecture::X86_64);
        assert_eq!(
            System::linux(m.nixos.hosts["here"].architecture).as_str(),
            "aarch64-linux"
        );
        assert_eq!(
            System::linux(m.nixos.hosts["there"].architecture).as_str(),
            "x86_64-linux"
        );
    }

    // The double is the derived form; the manifest never writes one down.
    #[test]
    fn the_nix_double_is_not_an_architecture() {
        assert!(
            Manifest::parse(
                r#"
                [nixos.hosts.a]
                placement = "metal"
                architecture = "x86_64-linux"
                features = []
                "#,
            )
            .is_err()
        );
    }

    #[test]
    fn a_host_takes_no_unknown_key() {
        let err = Manifest::parse(
            r#"
            [nixos.hosts.a]
            placement = "metal"
            architecture = "x86_64"
            features = []
            system = "x86_64-linux"
            "#,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("names no declared feature"),
            "{err}"
        );
    }

    #[test]
    fn embedded_is_retired() {
        let err = Manifest::parse(
            r#"
            [nixos.hosts.a]
            placement = "embedded"
            architecture = "aarch64"
            features = []
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("[runtime.hosts]"), "{err:#}");
    }

    #[test]
    fn runtime_hosts_refuse() {
        let err = Manifest::parse(
            r#"
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            features = []

            [runtime.hosts.sensor]
            architecture = "aarch64"
            "#,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("runtime hosts: not implemented"),
            "{err}"
        );
    }

    #[test]
    fn apps_refuse() {
        let err = Manifest::parse(
            r#"
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            features = []

            [apps.collector]
            source = "github:012-dev/collector"
            hosts = ["a"]
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("apps: not implemented"), "{err}");
    }

    #[test]
    fn a_cloud_member_carries_the_cluster_image() {
        let m = Manifest::parse(
            r#"
            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"

            [nixos.hosts.worker]
            placement = { cloud = "digital-ocean", size = "s-1vcpu-2gb", region = "syd1" }
            architecture = "x86_64"
            features = []
            "#,
        )
        .unwrap();
        assert_eq!(
            m.cluster.cloud.unwrap().image,
            "https://example.com/member-v1.qcow2.gz"
        );
    }

    #[test]
    fn the_image_and_a_cloud_member_imply_each_other() {
        let dead = Manifest::parse(
            r#"
            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"

            [nixos.hosts.worker]
            placement = "metal"
            architecture = "x86_64"
            features = []
            "#,
        )
        .unwrap_err();
        assert!(dead.to_string().contains("no host is placed"), "{dead}");

        let imageless = Manifest::parse(
            r#"
            [nixos.hosts.worker]
            placement = { cloud = "digital-ocean", size = "s-1vcpu-2gb", region = "syd1" }
            architecture = "x86_64"
            features = []
            "#,
        )
        .unwrap_err();
        assert!(
            imageless
                .to_string()
                .contains("host `worker` is placed in the cloud but [cluster.cloud] names no"),
            "{imageless}"
        );
    }

    #[test]
    fn an_unknown_provider_is_refused_by_name() {
        let err = Manifest::parse(
            r#"
            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"

            [nixos.hosts.worker]
            placement = { cloud = "hetzner", size = "cx22", region = "fsn1" }
            architecture = "x86_64"
            features = []
            "#,
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("hetzner") && err.contains("digital-ocean"),
            "{err}"
        );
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
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            features = []
            [nixos.hosts.b]
            placement = "metal"
            architecture = "x86_64"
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
            [nixos.hosts.a]
            placement = "metal"
            architecture = "x86_64"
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
            [nixos.hosts.a]
            placement = "metal"
            architecture = "x86_64"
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
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            features = []
            [nixos.hosts.b]
            placement = "metal"
            architecture = "x86_64"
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
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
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
                [nixos.hosts.a]
                placement = "metal"
                architecture = "aarch64"
                features = []
                "#,
            )
            .is_err()
        );
    }

    #[test]
    fn a_cloud_placement_takes_no_stray_keys() {
        let err = Manifest::parse(
            r#"
            [cluster.cloud]
            image = "https://example.com/member-v1.qcow2.gz"

            [nixos.hosts.worker]
            placement = { cloud = "digital-ocean", size = "s-1vcpu-2gb", region = "syd1", zone = "a" }
            architecture = "x86_64"
            features = []
            "#,
        )
        .unwrap_err();
        // The table's own field error survives: the bad key is named.
        let err = format!("{err:#}");
        assert!(err.contains("unknown field `zone`"), "{err}");
    }
}
