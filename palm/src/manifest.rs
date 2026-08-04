//! The manifest: `clusters/<c>/cluster.toml`, exactly as written — the
//! declaration grammar. Three keys mirror the data repo's three roots
//! (`features`, `settings`, `users`), so a category error is not expressible;
//! two host categories carry the embedded permutation in the grammar.

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub use protocol::lock::Placement;

// ---------------------------------------------------------------------------
// Validated string newtypes: parse, don't validate — a value that exists fits
// its grammar, checked at deserialization.

fn lower_kebab(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

macro_rules! name_type {
    ($(#[$doc:meta])* $name:ident, $check:expr, $grammar:expr) => {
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
                    bail!("`{s}` is not a valid {}: {}", stringify!($name), ($grammar)(&s));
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
                // `pad`, not `write_str`, so width and alignment flags apply.
                f.pad(&self.0)
            }
        }

        // `Ord` orders as the inner `str`, so a `BTreeMap<$name, _>` can be
        // indexed by `&str` without allocating.
        impl std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
    };
}

/// The widest a host name may be. The name is carried by every name derived
/// from it, and the tightest of those is the broker's: iggy caps a username at
/// 50 characters and the host's is `belmont-<host>`. An image name carries it
/// too, beside the cluster and the content hash.
const HOST_NAME_WIDEST: usize = 42;

name_type!(
    /// A host's name in the cluster.
    HostName,
    |s: &str| lower_kebab(s) && s.len() <= HOST_NAME_WIDEST,
    |s: &str| if s.len() > HOST_NAME_WIDEST {
        format!(
            "at most {HOST_NAME_WIDEST} characters — the broker caps `belmont-<host>` at 50, \
             and the image name carries the host beside the cluster and the content hash"
        )
    } else {
        "lowercase letters, digits and dashes".to_string()
    }
);

name_type!(
    /// An app's name — the same grammar as a host's, its own meaning.
    AppName,
    lower_kebab,
    |_: &str| "lowercase letters, digits and dashes"
);

name_type!(
    /// A top-level name in one of the three roots. Selection is top-level
    /// only: a path below the root would compose an unnamed set, so it is
    /// refused by naming the rule that replaces it.
    RootName,
    lower_kebab,
    |s: &str| if s.contains('/') {
        "selection is top-level only — a nested path composes an unnamed set; \
         make a named group in the tree whose default.nix imports what it wants"
    } else {
        "lowercase letters, digits and dashes"
    }
);

/// A machine architecture a NixOS host declares. No OS suffix — the host
/// category supplies it.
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

    /// The name a host declares — and the name `palm build` takes.
    pub fn as_str(self) -> &'static str {
        match self {
            Architecture::X86_64 => "x86_64",
            Architecture::Aarch64 => "aarch64",
        }
    }

    /// The nix double a `[nixos.hosts]` entry builds for: the architecture
    /// on Linux, derived and never written down.
    pub fn linux_double(self) -> &'static str {
        match self {
            Architecture::X86_64 => "x86_64-linux",
            Architecture::Aarch64 => "aarch64-linux",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// `[cluster]` — the pin's source and the service tables.
    pub cluster: Cluster,
    /// `[nixos]` — the hosts that hold a closure.
    #[serde(default)]
    pub nixos: Nixos,
    /// `[embedded]` — reserved: parsed and validated, acted on by nothing.
    /// The slot exists so adding embedded later is not a grammar change.
    #[serde(default)]
    pub embedded: Embedded,
    /// `[apps.<name>]` — parsed, and refused until the runtime redesign.
    #[serde(default)]
    pub apps: BTreeMap<AppName, ManifestApp>,
}

/// `[cluster]` — what holds for the whole cluster. There is no defaults
/// level: every host names what it gets.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cluster {
    /// The nixpkgs branch the cluster's hosts build from (`nixos-25.11`).
    /// `apply` resolves it to a revision; the lock holds the resolution.
    pub nixpkgs: String,
    /// The data repo's git url — where the cluster's declaration lives. The
    /// builder fetches BUILD revisions from here; declared intent, carried
    /// by the lock verbatim, never derived from any checkout's remotes.
    pub repo: String,
    /// `[cluster.services]` — what the cluster is.
    #[serde(default)]
    pub services: Services,
    /// `[cluster.app-services]` — what apps consume.
    #[serde(default, rename = "app-services")]
    pub app_services: AppServices,
    /// The cluster's own relay, reserved: the key parses and `validate`
    /// refuses it, so naming a relay is answered by a refusal that says the
    /// feature is unimplemented rather than by the unknown-key refusal.
    #[serde(default)]
    pub relay: Option<String>,
}

/// `[cluster.services]` — every service names its hosts the same way;
/// services with knobs extend that, none escape it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Services {
    pub log: Option<ServiceDecl>,
    pub object: Option<ObjectDecl>,
    pub builder: Option<BuilderDecl>,
}

/// `[cluster.app-services]` — an absent entry backs nothing.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppServices {
    pub database: Option<ServiceDecl>,
}

/// A service's placement: the hosts that run it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceDecl {
    pub hosts: Vec<HostName>,
}

/// The widest retention window a cluster may state, in days — ten years. The
/// collector holds the window as microseconds in a `u64`, which a window past
/// 213,503 days overflows into an arbitrarily short one.
const GRACE_DAYS_WIDEST: u32 = 3650;

/// `object = { hosts, grace-days }` — the durable replicas and the days a
/// tombstoned object lingers before collection. The window is a policy the
/// cluster states: the nix module takes it as a required option, so the
/// declaration is where it is written and the only place it lives.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectDecl {
    pub hosts: Vec<HostName>,
    #[serde(rename = "grace-days")]
    pub grace_days: u32,
}

/// `builder = { hosts, jobs, cores }`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuilderDecl {
    pub hosts: Vec<HostName>,
    /// nix `--max-jobs`; the default bounds rustc on the smallest host.
    #[serde(default = "default_jobs")]
    pub jobs: u32,
    /// nix `--cores`; 0 gives each job the whole machine.
    #[serde(default = "default_cores")]
    pub cores: u32,
}

fn default_jobs() -> u32 {
    2
}

fn default_cores() -> u32 {
    0
}

/// `[nixos]` — the NixOS host category.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nixos {
    #[serde(default)]
    pub hosts: BTreeMap<HostName, NixosHost>,
}

/// One NixOS host: how it comes to exist, what it builds for, and its
/// selections from the three roots — by top-level name only. No persist key
/// exists: persistence is derived, every module declaring its own.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NixosHost {
    pub placement: Placement,
    pub architecture: Architecture,
    #[serde(default)]
    pub features: Vec<RootName>,
    #[serde(default)]
    pub settings: Vec<RootName>,
    #[serde(default)]
    pub users: Vec<RootName>,
}

/// `[embedded]` — the reserved category: hosts that run mesh and runtime on
/// a fixed image. An embedded host selects no features, settings or users,
/// because it has no NixOS to configure.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Embedded {
    #[serde(default)]
    pub hosts: BTreeMap<HostName, EmbeddedHost>,
}

/// One embedded host. `architecture` is free text (`xtensa` has no double to
/// derive); nothing reads it yet.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddedHost {
    pub placement: Placement,
    pub architecture: String,
}

/// `[apps.<name>]` — one app placed onto hosts of either category.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestApp {
    /// A flake ref, e.g. `github:012-dev/app-name`.
    pub source: String,
    pub hosts: Vec<HostName>,
}

/// The first name that appears twice.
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

    /// Each declared service: its grammar name, its hosts, and whether it
    /// may name more than one host.
    pub fn declared_services(&self) -> impl Iterator<Item = (&'static str, &[HostName], bool)> {
        let services = &self.cluster.services;
        [
            ("log", services.log.as_ref().map(|s| &s.hosts), false),
            ("object", services.object.as_ref().map(|s| &s.hosts), true),
            (
                "builder",
                services.builder.as_ref().map(|s| &s.hosts),
                false,
            ),
            (
                "database",
                self.cluster
                    .app_services
                    .database
                    .as_ref()
                    .map(|s| &s.hosts),
                false,
            ),
        ]
        .into_iter()
        .filter_map(|(name, hosts, plural)| hosts.map(|h| (name, h.as_slice(), plural)))
    }

    /// Invariants the types can't express alone: relations between fields.
    fn validate(&self) -> Result<()> {
        if !self.apps.is_empty() {
            bail!(
                "cluster.toml declares [apps]; apps: not implemented — remove the section, \
                 then run palm check"
            );
        }
        if self.cluster.relay.is_some() {
            bail!(
                "cluster.toml names a relay; relay: not implemented and the mesh uses n0's \
                 default relays — remove the key, then run palm check"
            );
        }
        if self.cluster.nixpkgs.trim().is_empty() {
            bail!("[cluster] nixpkgs is empty — name the branch the hosts build from");
        }
        if self.cluster.repo.trim().is_empty() {
            bail!("[cluster] repo is empty — name the data repo's git url");
        }
        if self.nixos.hosts.is_empty() && self.embedded.hosts.is_empty() {
            bail!(
                "cluster.toml declares no hosts; a cluster is the hosts it names — add a \
                 [nixos.hosts.<name>] table"
            );
        }
        if let Some(name) = self.nixos.hosts.keys().find_map(|h| {
            self.embedded
                .hosts
                .contains_key(h.as_str())
                .then_some(h.as_str())
        }) {
            bail!(
                "`{name}` is declared in both [nixos.hosts] and [embedded.hosts]; a host \
                 belongs to one — drop the declaration that does not apply"
            );
        }
        if let Some(object) = &self.cluster.services.object {
            if object.grace_days == 0 {
                bail!(
                    "[cluster.services.object] declares `grace-days = 0`; the builder's \
                     durability wait is bounded by the grace window and a zero window deadlocks it \
                     — declare at least 1, then run palm check"
                );
            }
            if object.grace_days > GRACE_DAYS_WIDEST {
                bail!(
                    "[cluster.services.object] declares `grace-days = {}`; the collector holds \
                     the window in microseconds and a wider one wraps to a window shorter than \
                     the one declared — declare at most {GRACE_DAYS_WIDEST}, then run palm check",
                    object.grace_days
                );
            }
        }
        for (service, hosts, plural) in self.declared_services() {
            if hosts.is_empty() {
                bail!(
                    "service `{service}` names no host; a declared service runs somewhere — \
                     name a host, or drop the service"
                );
            }
            if !plural && hosts.len() > 1 {
                bail!(
                    "service `{service}` names {} hosts; multiple hosts for {service}: not \
                     implemented — name exactly one",
                    hosts.len()
                );
            }
            if let Some(dup) = first_duplicate(hosts.iter().map(|h| h.as_str())) {
                bail!("service `{service}` names `{dup}` twice — list each host once");
            }
            for host in hosts {
                if !self.nixos.hosts.contains_key(host.as_str()) {
                    bail!(
                        "service `{service}` names host `{host}` and [nixos.hosts] declares no \
                         such host — declare it, or name one that is declared"
                    );
                }
            }
        }
        for (host, decl) in &self.nixos.hosts {
            for (root, names) in [
                ("features", &decl.features),
                ("settings", &decl.settings),
                ("users", &decl.users),
            ] {
                if let Some(dup) = first_duplicate(names.iter().map(|n| n.as_str())) {
                    bail!("host `{host}`: {root} lists `{dup}` twice — list each name once");
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The grammar's own example, in the 1.1 multi-line inline style the
    /// cluster file is written in.
    const CLUSTER: &str = r#"
        [cluster]
        nixpkgs = "nixos-unstable"
        repo = "https://github.com/012-dev/fixture.git"

        [cluster.services]
        log     = { hosts = ["dev-3"] }
        object  = { hosts = ["local-server"], grace-days = 30 }
        builder = { hosts = ["local-server"], jobs = 2, cores = 4 }

        [cluster.app-services]
        database = { hosts = ["dev-3"] }

        [nixos.hosts]
        local-server = {
          placement    = "metal",
          architecture = "x86_64",
          features     = ["dev", "shell"],
          settings     = ["base"],
          users        = ["dyl"],
        }
        dev-3 = {
          placement    = "metal",
          architecture = "aarch64",
          features     = ["dev", "shell"],
          settings     = ["base"],
          users        = ["dyl"],
        }
    "#;

    #[test]
    fn the_grammar_parses_its_own_example() {
        let m = Manifest::parse(CLUSTER).unwrap();
        assert_eq!(m.cluster.nixpkgs, "nixos-unstable");
        let host = &m.nixos.hosts["dev-3"];
        assert_eq!(host.architecture.linux_double(), "aarch64-linux");
        assert_eq!(host.placement, Placement::Metal);
        assert_eq!(
            host.settings,
            [RootName::try_from("base".to_string()).unwrap()]
        );
        assert_eq!(host.users, [RootName::try_from("dyl".to_string()).unwrap()]);
        assert_eq!(m.cluster.services.object.as_ref().unwrap().grace_days, 30);
        assert_eq!(m.cluster.services.builder.as_ref().unwrap().cores, 4);
        let names: Vec<_> = m.declared_services().map(|(n, _, _)| n).collect();
        assert_eq!(names, ["log", "object", "builder", "database"]);
    }

    /// The cloud placement is written in the provider's own fields, tagged by
    /// `cloud`, and a size is written as a size: the grammar is the
    /// provider's, so `disk-gb` is a number where `zone` is a string.
    #[test]
    fn a_cloud_host_is_a_tagged_table() {
        let m = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"

            [nixos.hosts]
            cloud-1 = {
              placement    = { cloud = "gcp", machine-type = "e2-small", zone = "us-central1-a" },
              architecture = "x86_64",
              features     = ["shell"],
              settings     = ["base"],
              users        = ["dyl"],
            }
            builder-1 = {
              placement    = { cloud = "gcp", machine-type = "e2-standard-2",
                               zone = "australia-southeast1-b", disk-gb = 100 },
              architecture = "x86_64",
            }
            "#,
        )
        .unwrap();
        match &m.nixos.hosts["cloud-1"].placement {
            Placement::Cloud { provider, fields } => {
                assert_eq!(*provider, protocol::lock::Provider::Gcp);
                assert_eq!(fields["machine-type"], "e2-small");
                assert_eq!(fields["zone"], "us-central1-a");
                assert!(!fields.contains_key("disk-gb"), "the minimum is optional");
            }
            other => panic!("parsed {other:?}"),
        }
        match &m.nixos.hosts["builder-1"].placement {
            Placement::Cloud { fields, .. } => assert_eq!(fields["disk-gb"], "100"),
            other => panic!("parsed {other:?}"),
        }
    }

    /// Selection is top-level only: the refusal names the rule that replaces
    /// the nested path.
    #[test]
    fn a_nested_feature_path_is_refused_by_the_named_group_rule() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            features = ["shell/tmux"]
            "#,
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("top-level only"), "{err}");
        assert!(err.contains("named group"), "{err}");
    }

    /// There is no cluster-wide defaults level: every host names what it gets.
    #[test]
    fn the_defaults_level_is_gone() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [nixos]
            features = ["base"]
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("features"), "{err:#}");
    }

    /// No host declares a persist set — persistence is derived, module by
    /// module.
    #[test]
    fn the_persist_key_is_gone() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            persist = ["/home/dyl"]
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("persist"), "{err:#}");
    }

    /// The relay key holds its place in the grammar: a cluster that names one
    /// is answered by what the platform does not do yet, which is a different
    /// answer from the one a typo gets.
    #[test]
    fn the_relay_key_parses_and_refuses() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            relay = "default"
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            "#,
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("relay: not implemented"), "{err}");
        assert!(!err.contains("unknown field"), "{err}");
    }

    /// The builder fetches revisions from the declared remote, so a cluster
    /// without one is refused: intent is written down, never discovered.
    #[test]
    fn the_repo_remote_is_declared() {
        let m = Manifest::parse(CLUSTER).unwrap();
        assert_eq!(m.cluster.repo, "https://github.com/012-dev/fixture.git");

        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = " "
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("repo"), "{err:#}");
    }

    #[test]
    fn nixpkgs_is_required() {
        let err = Manifest::parse(
            r#"
            [cluster]
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("nixpkgs"), "{err:#}");
    }

    /// `[embedded.hosts]` is reserved: it parses, it validates, and nothing
    /// acts on it. An embedded host selects nothing, because it has no NixOS
    /// to configure.
    #[test]
    fn an_embedded_host_parses_and_selects_nothing() {
        let m = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"

            [embedded.hosts]
            esp32-1 = { placement = "metal", architecture = "xtensa" }

            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            "#,
        )
        .unwrap();
        assert_eq!(m.embedded.hosts["esp32-1"].architecture, "xtensa");

        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [embedded.hosts]
            esp32-1 = { placement = "metal", architecture = "xtensa", features = ["shell"] }
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("features"), "{err:#}");
    }

    #[test]
    fn a_name_cannot_sit_in_both_categories() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            [embedded.hosts.a]
            placement = "metal"
            architecture = "xtensa"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("both"), "{err:#}");
    }

    #[test]
    fn apps_parse_and_refuse() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            [apps.app-name]
            source = "github:012-dev/app-name"
            hosts = ["a"]
            "#,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("apps: not implemented"),
            "{err:#}"
        );
    }

    #[test]
    fn a_service_must_name_a_declared_host() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [cluster.services]
            log = { hosts = ["ghost"] }
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("ghost"), "{err:#}");
    }

    #[test]
    fn a_singular_service_refuses_plurality_and_object_accepts_it() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [cluster.services]
            log = { hosts = ["a", "b"] }
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            [nixos.hosts.b]
            placement = "metal"
            architecture = "x86_64"
            "#,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("multiple hosts for log"),
            "{err:#}"
        );

        let m = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [cluster.services]
            object = { hosts = ["a", "b"], grace-days = 30 }
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            [nixos.hosts.b]
            placement = "metal"
            architecture = "x86_64"
            "#,
        )
        .unwrap();
        let object = m.cluster.services.object.unwrap();
        assert_eq!(object.hosts.len(), 2);
        assert_eq!(object.grace_days, 30);
    }

    /// The retention window is the cluster's to state: an object service
    /// without one is refused, naming the key it wants.
    #[test]
    fn the_object_store_states_its_retention() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [cluster.services]
            object = { hosts = ["a"] }
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("grace-days"), "{err:#}");
    }

    /// A zero grace window would collapse replication's want-set to
    /// rooted-only and deadlock the builder's durability wait.
    #[test]
    fn a_zero_grace_window_is_refused() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-25.11"
            repo = "https://github.com/012-dev/fixture.git"
            [cluster.services]
            object = { hosts = ["a"], grace-days = 0 }
            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("at least 1"), "{err:#}");
    }

    /// The collector holds the window in microseconds, so a window wide enough
    /// to wrap that arithmetic is refused where it is written — a wrapped
    /// window collects bytes no host can fetch back.
    #[test]
    fn a_grace_window_past_ten_years_is_refused() {
        let cluster = |days: u32| {
            format!(
                r#"
                [cluster]
                nixpkgs = "nixos-25.11"
                repo = "https://github.com/012-dev/fixture.git"
                [cluster.services]
                object = {{ hosts = ["a"], grace-days = {days} }}
                [nixos.hosts.a]
                placement = "metal"
                architecture = "aarch64"
                "#
            )
        };
        assert_eq!(
            Manifest::parse(&cluster(GRACE_DAYS_WIDEST))
                .unwrap()
                .cluster
                .services
                .object
                .unwrap()
                .grace_days,
            GRACE_DAYS_WIDEST
        );
        for days in [GRACE_DAYS_WIDEST + 1, 213_504, u32::MAX] {
            let err = Manifest::parse(&cluster(days)).unwrap_err();
            assert!(format!("{err:#}").contains("at most 3650"), "{err:#}");
        }
    }

    /// Every name derived from a host's carries it, and the tightest of them is
    /// the broker's `belmont-<host>` — a name past the bound fails to join the
    /// log before a build is ever published, so the declaration refuses it.
    #[test]
    fn a_host_name_wider_than_its_derived_names_is_refused() {
        let name = |width: usize| {
            Manifest::parse(&format!(
                r#"
                [cluster]
                nixpkgs = "nixos-unstable"
                repo = "https://github.com/012-dev/fixture.git"
                [nixos.hosts.{}]
                placement = "metal"
                architecture = "aarch64"
                "#,
                "a".repeat(width)
            ))
        };
        assert!(name(HOST_NAME_WIDEST).is_ok());
        let err = name(HOST_NAME_WIDEST + 1).unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("at most 42 characters"), "{err}");
        assert!(err.contains("belmont-<host>"), "{err}");
    }

    // The double is derived; the manifest never writes one down.
    #[test]
    fn the_nix_double_is_not_an_architecture() {
        assert!(
            Manifest::parse(
                r#"
                [cluster]
                nixpkgs = "nixos-unstable"
                repo = "https://github.com/012-dev/fixture.git"
                [nixos.hosts.a]
                placement = "metal"
                architecture = "x86_64-linux"
                "#,
            )
            .is_err()
        );
    }
}
