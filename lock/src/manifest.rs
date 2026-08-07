//! The manifest: `clusters/<c>/cluster.toml`, exactly as written — the
//! declaration grammar, and the one reader of it in the workspace. Three keys
//! mirror the data repo's three roots (`features`, `settings`, `users`), so a
//! category error is not expressible; two host categories carry the embedded
//! permutation in the grammar.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use identity::Name;
use serde::Deserialize;

use crate::cluster::MANIFEST;
use crate::host::{Location, ROOT};
use crate::secret::places;
use crate::service::Service;
use crate::tree::{self, Root, RootName};

/// A machine architecture a NixOS host declares. No OS suffix — the host
/// category supplies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) enum Architecture {
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "aarch64")]
    Aarch64,
}

impl Architecture {
    /// The nix double a `[nixos.hosts]` entry builds for: the architecture on
    /// Linux, derived and never written down.
    pub(crate) fn linux_double(self) -> &'static str {
        match self {
            Architecture::X86_64 => "x86_64-linux",
            Architecture::Aarch64 => "aarch64-linux",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    /// `[cluster]` — the pin's source and the service tables.
    pub(crate) cluster: Cluster,
    /// `[nixos]` — the hosts that hold a closure.
    #[serde(default)]
    pub(crate) nixos: Nixos,
    /// `[embedded]` — reserved: parsed and validated, acted on by nothing.
    /// The slot exists so adding embedded later is not a grammar change.
    #[serde(default)]
    embedded: Embedded,
    /// `[apps.<name>]` — parsed, and refused until the runtime redesign, the
    /// same slot `[cluster.app-services]` is.
    #[serde(default)]
    apps: Option<toml::Table>,
}

/// `[cluster]` — what holds for the whole cluster. There is no defaults level:
/// every host names what it gets.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cluster {
    /// The nixpkgs branch the cluster's hosts build from (`nixos-25.11`).
    /// Authoring resolves it to a revision; the lock holds the resolution.
    pub(crate) nixpkgs: String,
    /// The data repo's git url — where the cluster's declaration lives, and
    /// where the builder fetches BUILD revisions from. The lock carries it
    /// verbatim.
    pub(crate) repo: String,
    /// `[cluster.services]` — what the cluster is.
    #[serde(default)]
    pub(crate) services: Services,
    /// `[cluster.app-services]` — parsed, and refused until the runtime
    /// redesign: an app-service backs an app, and apps are refused above.
    #[serde(default, rename = "app-services")]
    app_services: Option<toml::Table>,
    /// The cluster's own relay, reserved: the key parses and `validate`
    /// refuses it by name, so a declaration reaching for it reads "not
    /// implemented".
    #[serde(default)]
    relay: Option<String>,
}

/// `[cluster.services]` — every service names its hosts the same way; services
/// with knobs extend that, none escape it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Services {
    pub(crate) log: Option<ServiceDecl>,
    pub(crate) object: Option<ObjectDecl>,
    pub(crate) builder: Option<BuilderDecl>,
}

impl Services {
    /// The hosts a service is declared on, or `None` where the cluster does
    /// not declare it.
    fn hosts(&self, service: Service) -> Option<&[Name]> {
        match service {
            Service::Log => self.log.as_ref().map(|s| s.hosts.as_slice()),
            Service::Object => self.object.as_ref().map(|s| s.hosts.as_slice()),
            Service::Builder => self.builder.as_ref().map(|s| s.hosts.as_slice()),
        }
    }
}

/// A service's placement: the hosts that run it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServiceDecl {
    pub(crate) hosts: Vec<Name>,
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
pub(crate) struct ObjectDecl {
    pub(crate) hosts: Vec<Name>,
    #[serde(rename = "grace-days")]
    pub(crate) grace_days: u32,
}

/// `builder = { hosts, jobs, cores }`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuilderDecl {
    pub(crate) hosts: Vec<Name>,
    /// nix `--max-jobs`; the default bounds rustc on the smallest host.
    #[serde(default = "default_jobs")]
    pub(crate) jobs: u32,
    /// nix `--cores`; 0 gives each job the whole machine.
    #[serde(default = "default_cores")]
    pub(crate) cores: u32,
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
pub(crate) struct Nixos {
    #[serde(default)]
    pub(crate) hosts: BTreeMap<Name, NixosHost>,
}

/// One NixOS host: where it exists, what it builds for, and its selections
/// from the three roots — by top-level name only. Persistence is derived:
/// every module declares its own.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NixosHost {
    pub(crate) location: Location,
    pub(crate) architecture: Architecture,
    #[serde(default)]
    pub(crate) features: Vec<RootName>,
    #[serde(default)]
    pub(crate) settings: Vec<RootName>,
    #[serde(default)]
    pub(crate) users: Vec<RootName>,
}

impl NixosHost {
    /// The names the host selects from `root`.
    fn names(&self, root: Root) -> &[RootName] {
        match root {
            Root::Features => &self.features,
            Root::Settings => &self.settings,
            Root::Users => &self.users,
        }
    }

    /// What the host selects, each name with the root it comes from, in
    /// placement order.
    fn selected(&self) -> impl Iterator<Item = (Root, &RootName)> {
        Root::ALL
            .into_iter()
            .flat_map(|root| self.names(root).iter().map(move |name| (root, name)))
    }

    /// Whether the host's selections place a tree-relative `src` on it. Pure
    /// in the declaration and the path, so it answers for a file being sealed
    /// for the first time — before any lock has walked it.
    pub(crate) fn places(&self, src: &Path) -> bool {
        // A `~` placement outside `users/` belongs to a principal, and every
        // user a host declares is one: `root` is refused at the parse.
        let users = !self.users.is_empty();
        self.selected().any(|(root, name)| {
            let unit = Path::new(root.as_str()).join(name.as_str());
            match tree::tree_of(&unit, src) {
                Some(("home", _)) => places(root, "~", users),
                Some(_) => true,
                None => false,
            }
        })
    }
}

/// `[embedded]` — the reserved category: hosts that run mesh and runtime on a
/// fixed image. An embedded host selects no features, settings or users,
/// because it has no NixOS to configure.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Embedded {
    #[serde(default)]
    hosts: BTreeMap<Name, EmbeddedHost>,
}

/// One embedded host. `architecture` is free text (`xtensa` has no double to
/// derive). The fields are the parse's own validation: the reserved category
/// is held to its grammar, and nothing reads it.
#[expect(
    dead_code,
    reason = "[embedded.hosts] is parsed and validated, and read by nothing"
)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmbeddedHost {
    location: Location,
    architecture: String,
}

/// The first name that appears twice.
fn first_duplicate<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = std::collections::BTreeSet::new();
    names.into_iter().find(|name| !seen.insert(*name))
}

impl Manifest {
    /// The declaration in `dir`, the cluster directory.
    pub(crate) fn read(dir: &Path) -> Result<Self> {
        let path = dir.join(MANIFEST);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        Manifest::parse(&text).with_context(|| path.display().to_string())
    }

    fn parse(text: &str) -> Result<Self> {
        let manifest: Manifest = toml::from_str(text).context("parsing cluster manifest")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// The nixpkgs branch the cluster declares — the one manifest value a
    /// resolution is made from, read by the verb that resolves it.
    pub(crate) fn nixpkgs(&self) -> &str {
        &self.cluster.nixpkgs
    }

    /// Each service the declaration runs, with its hosts.
    fn declared_services(&self) -> impl Iterator<Item = (Service, &[Name])> {
        Service::ALL
            .into_iter()
            .filter_map(|service| self.cluster.services.hosts(service).map(|h| (service, h)))
    }

    /// Invariants the types can't express alone: relations between fields.
    fn validate(&self) -> Result<()> {
        if self.apps.is_some() {
            bail!(
                "cluster.toml declares [apps]; apps: not implemented — remove the section, \
                 then re-run"
            );
        }
        if self.cluster.app_services.is_some() {
            bail!(
                "cluster.toml declares [cluster.app-services]; app-services back apps, and \
                 apps: not implemented — remove the section, then re-run"
            );
        }
        if self.cluster.relay.is_some() {
            bail!(
                "cluster.toml names a relay; relay: not implemented and the mesh uses n0's \
                 default relays — remove the key, then re-run"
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
                     durability wait is bounded by the grace window and a zero window deadlocks \
                     it — declare at least 1, then re-run"
                );
            }
            if object.grace_days > GRACE_DAYS_WIDEST {
                bail!(
                    "[cluster.services.object] declares `grace-days = {}`; the collector holds \
                     the window in microseconds and a wider one wraps to a window shorter than \
                     the one declared — declare at most {GRACE_DAYS_WIDEST}, then re-run",
                    object.grace_days
                );
            }
        }
        for (service, hosts) in self.declared_services() {
            if hosts.is_empty() {
                bail!(
                    "service `{service}` names no host; a declared service runs somewhere — \
                     name a host, or drop the service"
                );
            }
            if !service.replicated() && hosts.len() > 1 {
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
            for root in Root::ALL {
                if let Some(dup) = first_duplicate(decl.names(root).iter().map(RootName::as_str)) {
                    bail!("host `{host}`: {root} lists `{dup}` twice — list each name once");
                }
            }
            if decl.users.iter().any(|user| user.as_str() == ROOT) {
                bail!(
                    "host `{host}`: `{ROOT}` is not a user — root-owned files are placed by \
                     absolute path; remove it from `users`, then re-run"
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Provider;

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

        [nixos.hosts]
        local-server = {
          location     = "metal",
          architecture = "x86_64",
          features     = ["dev", "shell"],
          settings     = ["base"],
          users        = ["dyl"],
        }
        dev-3 = {
          location     = "metal",
          architecture = "aarch64",
          features     = ["dev", "shell"],
          settings     = ["base"],
          users        = ["dyl"],
        }
    "#;

    #[test]
    fn the_grammar_parses_its_own_example() {
        let m = Manifest::parse(CLUSTER).unwrap();
        assert_eq!(m.nixpkgs(), "nixos-unstable");
        let host = &m.nixos.hosts["dev-3"];
        assert_eq!(host.architecture.linux_double(), "aarch64-linux");
        assert_eq!(host.location, Location::Metal);
        assert_eq!(host.settings, ["base".parse::<RootName>().unwrap()]);
        assert_eq!(m.cluster.services.object.as_ref().unwrap().grace_days, 30);
        assert_eq!(m.cluster.services.builder.as_ref().unwrap().cores, 4);
        let names: Vec<_> = m.declared_services().map(|(s, _)| s.as_str()).collect();
        assert_eq!(names, ["log", "object", "builder"]);
    }

    /// A host is placed by `location`, and a cloud one is written in the
    /// provider's own fields, tagged by `cloud`: a size is written as a size,
    /// because the grammar is the provider's.
    #[test]
    fn a_cloud_host_is_a_tagged_table() {
        let m = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"

            [nixos.hosts]
            cloud-1 = {
              location     = { cloud = "gcp", machine-type = "e2-small", zone = "us-central1-a" },
              architecture = "x86_64",
              features     = ["shell"],
            }
            builder-1 = {
              location     = { cloud = "gcp", disk-gb = 100 },
              architecture = "x86_64",
            }
            "#,
        )
        .unwrap();
        match &m.nixos.hosts["cloud-1"].location {
            Location::Cloud { provider, fields } => {
                assert_eq!(*provider, Provider::Gcp);
                assert_eq!(fields["machine-type"], "e2-small");
                assert!(!fields.contains_key("disk-gb"), "the minimum is optional");
            }
            other => panic!("parsed {other:?}"),
        }
        match &m.nixos.hosts["builder-1"].location {
            Location::Cloud { fields, .. } => assert_eq!(fields["disk-gb"], "100"),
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
            location = "metal"
            architecture = "aarch64"
            features = ["shell/tmux"]
            "#,
        )
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("top-level only"), "{err}");
        assert!(err.contains("named group"), "{err}");
    }

    /// The reserved slots parse and refuse by name: a declaration reaching for
    /// something unimplemented is answered differently from a typo.
    #[test]
    fn the_reserved_slots_parse_and_refuse() {
        let refusal = |body: &str| {
            format!(
                "{:#}",
                Manifest::parse(&format!(
                    r#"
                    [cluster]
                    nixpkgs = "nixos-unstable"
                    repo = "https://github.com/012-dev/fixture.git"
                    {body}
                    [nixos.hosts.a]
                    location = "metal"
                    architecture = "aarch64"
                    "#
                ))
                .unwrap_err()
            )
        };
        for (body, named) in [
            ("relay = \"default\"", "relay: not implemented"),
            (
                "[cluster.app-services]\ndatabase = { hosts = [\"a\"] }",
                "apps: not implemented",
            ),
            (
                "[apps.app-name]\nsource = \"github:012-dev/app-name\"\nhosts = [\"a\"]",
                "apps: not implemented",
            ),
        ] {
            let err = refusal(body);
            assert!(err.contains(named), "{err}");
            assert!(!err.contains("unknown field"), "{err}");
        }
    }

    /// No host declares a persist set, and none declares a nix double —
    /// persistence and the double are both derived.
    #[test]
    fn the_derived_keys_are_not_declarations() {
        for key in [
            "persist = [\"/home/dyl\"]",
            "architecture = \"x86_64-linux\"",
        ] {
            assert!(
                Manifest::parse(&format!(
                    r#"
                    [cluster]
                    nixpkgs = "nixos-unstable"
                    repo = "https://github.com/012-dev/fixture.git"
                    [nixos.hosts.a]
                    location = "metal"
                    architecture = "aarch64"
                    {key}
                    "#
                ))
                .is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn a_cluster_states_its_pin_and_its_remote() {
        let m = Manifest::parse(CLUSTER).unwrap();
        assert_eq!(m.cluster.repo, "https://github.com/012-dev/fixture.git");
        for body in ["repo = \" \"", "nixpkgs = \"\""] {
            assert!(
                Manifest::parse(&format!(
                    r#"
                    [cluster]
                    nixpkgs = "nixos-unstable"
                    repo = "https://github.com/012-dev/fixture.git"
                    {body}
                    [nixos.hosts.a]
                    location = "metal"
                    architecture = "aarch64"
                    "#
                ))
                .is_err(),
                "{body}"
            );
        }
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
            esp32-1 = { location = "metal", architecture = "xtensa" }

            [nixos.hosts.a]
            location = "metal"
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
            esp32-1 = { location = "metal", architecture = "xtensa", features = ["shell"] }
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("features"), "{err:#}");
    }

    /// `root` is no user: a root-owned file is placed by absolute path, which
    /// renders with root's own ownership, so the declaration refuses the name
    /// where it is written.
    #[test]
    fn root_is_no_user_a_host_declares() {
        let err = format!(
            "{:#}",
            Manifest::parse(
                r#"
                [cluster]
                nixpkgs = "nixos-unstable"
                repo = "https://github.com/012-dev/fixture.git"
                [nixos.hosts.a]
                location = "metal"
                architecture = "aarch64"
                users = ["root"]
                "#
            )
            .unwrap_err()
        );
        assert!(err.contains("`root` is not a user"), "{err}");
    }

    #[test]
    fn a_name_cannot_sit_in_both_categories() {
        let err = Manifest::parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [nixos.hosts.a]
            location = "metal"
            architecture = "aarch64"
            [embedded.hosts.a]
            location = "metal"
            architecture = "xtensa"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("both"), "{err:#}");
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
            location = "metal"
            architecture = "aarch64"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("ghost"), "{err:#}");
    }

    #[test]
    fn a_singular_service_refuses_plurality_and_object_accepts_it() {
        let cluster = |services: &str| {
            format!(
                r#"
                [cluster]
                nixpkgs = "nixos-unstable"
                repo = "https://github.com/012-dev/fixture.git"
                [cluster.services]
                {services}
                [nixos.hosts.a]
                location = "metal"
                architecture = "aarch64"
                [nixos.hosts.b]
                location = "metal"
                architecture = "x86_64"
                "#
            )
        };
        let err = Manifest::parse(&cluster(r#"log = { hosts = ["a", "b"] }"#)).unwrap_err();
        assert!(
            format!("{err:#}").contains("multiple hosts for log"),
            "{err:#}"
        );

        let m = Manifest::parse(&cluster(
            r#"object = { hosts = ["a", "b"], grace-days = 30 }"#,
        ))
        .unwrap();
        let object = m.cluster.services.object.unwrap();
        assert_eq!(object.hosts.len(), 2);
        assert_eq!(object.grace_days, 30);
    }

    /// The retention window is the cluster's to state, and it is held to the
    /// arithmetic the collector performs: a window it cannot hold is refused
    /// where it is written.
    #[test]
    fn the_object_stores_retention_window_is_stated_and_bounded() {
        let cluster = |object: &str| {
            format!(
                r#"
                [cluster]
                nixpkgs = "nixos-25.11"
                repo = "https://github.com/012-dev/fixture.git"
                [cluster.services]
                object = {object}
                [nixos.hosts.a]
                location = "metal"
                architecture = "aarch64"
                "#
            )
        };
        for (object, named) in [
            (r#"{ hosts = ["a"] }"#, "grace-days"),
            (r#"{ hosts = ["a"], grace-days = 0 }"#, "at least 1"),
            (r#"{ hosts = ["a"], grace-days = 3651 }"#, "at most 3650"),
            (
                r#"{ hosts = ["a"], grace-days = 4294967295 }"#,
                "at most 3650",
            ),
        ] {
            let err = format!("{:#}", Manifest::parse(&cluster(object)).unwrap_err());
            assert!(err.contains(named), "{err}");
        }
        assert!(Manifest::parse(&cluster(r#"{ hosts = ["a"], grace-days = 3650 }"#)).is_ok());
    }

    /// A host's name is the DNS label `identity` holds it to — it becomes the
    /// host's `networking.hostName` — so the declaration refuses anything else
    /// where it is written.
    #[test]
    fn a_host_name_is_the_label_identity_holds_it_to() {
        let name = |host: &str| {
            Manifest::parse(&format!(
                r#"
                [cluster]
                nixpkgs = "nixos-unstable"
                repo = "https://github.com/012-dev/fixture.git"
                [nixos.hosts.{host}]
                location = "metal"
                architecture = "aarch64"
                "#
            ))
        };
        assert!(name(&"a".repeat(63)).is_ok());
        let err = format!("{:#}", name(&"a".repeat(64)).unwrap_err());
        assert!(err.contains("DNS label"), "{err}");
    }
}
