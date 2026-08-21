//! The manifest: `clusters/<c>/cluster.toml`, exactly as written. It is the
//! declaration grammar, and the one reader of it in the workspace. Three keys
//! mirror the data repo's three roots (`features`, `settings`, `users`), so a
//! category error is not expressible; two host categories carry the embedded
//! permutation in the grammar.

use std::collections::BTreeMap;
use std::path::Path;

use identity::Name;
use serde::Deserialize;

use crate::cluster::MANIFEST;
use crate::error::{Error, Result};
use crate::host::{Location, Selects, UserName};
use crate::secret::places;
use crate::service;
use crate::tree::{self, Root, RootName};

/// A machine architecture a NixOS host declares. No OS suffix: the host
/// category supplies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) enum Architecture {
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "aarch64")]
    Aarch64,
}

impl Architecture {
    /// Returns the nix system a `[nixos.hosts]` entry builds for: the
    /// architecture on Linux, derived and never written down.
    pub(crate) fn linux_system(self) -> &'static str {
        match self {
            Architecture::X86_64 => "x86_64-linux",
            Architecture::Aarch64 => "aarch64-linux",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    /// `[cluster]`: the pin's source and the service tables.
    pub(crate) cluster: Cluster,
    /// `[nixos]`: the hosts that hold a closure.
    #[serde(default)]
    pub(crate) nixos: Nixos,
    /// `[embedded]`, reserved: parsed and validated, acted on by nothing.
    ///
    /// The slot exists so adding embedded later is not a grammar change.
    #[serde(default)]
    embedded: Embedded,
    /// `[apps.<name>]`, parsed and refused until the runtime redesign, the
    /// same slot `[cluster.app-services]` is.
    #[serde(default)]
    apps: Option<toml::Table>,
}

/// `[cluster]`: what holds for the whole cluster. There is no defaults level:
/// every host names what it gets.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cluster {
    /// The nixpkgs branch the cluster's hosts build from (`nixos-25.11`).
    ///
    /// Authoring resolves it to a revision; the lock holds the resolution.
    pub(crate) nixpkgs: String,
    /// The data repo's git url, where the cluster's declaration lives and where
    /// the builder fetches the revisions it publishes as `Head`.
    ///
    /// The lock carries it verbatim.
    pub(crate) repo: String,
    /// `[cluster.services]`: what the cluster is.
    #[serde(default)]
    pub(crate) services: Services,
    /// `[cluster.app-services]`, parsed and refused until the runtime redesign.
    ///
    /// An app-service backs an app, and apps are refused above.
    #[serde(default, rename = "app-services")]
    app_services: Option<toml::Table>,
    /// The cluster's own relay, reserved.
    ///
    /// The key parses and `validate` refuses it by name, so a declaration
    /// reaching for it reads "not implemented".
    #[serde(default)]
    relay: Option<String>,
}

/// `[cluster.services]`: every service names its hosts the same way.
///
/// Services with knobs extend that, and none escape it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Services {
    pub(crate) log: Option<Service>,
    pub(crate) object: Option<Object>,
    pub(crate) builder: Option<Builder>,
}

impl Services {
    /// Returns the hosts a service is declared on, or `None` where the cluster
    /// does not declare it.
    fn hosts(&self, service: service::Service) -> Option<&[Name]> {
        match service {
            service::Service::Log => self.log.as_ref().map(|s| s.hosts.as_slice()),
            service::Service::Object => self.object.as_ref().map(|s| s.hosts.as_slice()),
            service::Service::Builder => self.builder.as_ref().map(|s| s.hosts.as_slice()),
        }
    }
}

/// A service's placement: the hosts that run it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Service {
    pub(crate) hosts: Vec<Name>,
}

/// The longest retention window a cluster may state, in days: ten years.
///
/// The collector holds the window as microseconds in a `u64`, which a window
/// past 213,503 days overflows into an arbitrarily short one.
const GRACE_DAYS_MAX: u32 = 3650;

/// `object = { hosts, grace-days }`: the durable replicas and the days an
/// unrooted object lingers before collection.
///
/// The window is a policy the cluster states: the nix module takes it as a
/// required option, so the declaration is where it is written and the only
/// place it lives.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Object {
    pub(crate) hosts: Vec<Name>,
    #[serde(rename = "grace-days")]
    pub(crate) grace_days: u32,
}

/// `builder = { hosts, jobs, cores }`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Builder {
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

/// `[nixos]`: the NixOS host category.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Nixos {
    #[serde(default)]
    pub(crate) hosts: BTreeMap<Name, NixosHost>,
}

/// One NixOS host: where it exists, what it builds for, and its selections from
/// the three roots, by top-level name only.
///
/// Persistence is derived: every module declares its own.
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
    pub(crate) users: Vec<UserName>,
}

impl Selects for NixosHost {
    fn features(&self) -> &[RootName] {
        &self.features
    }

    fn settings(&self) -> &[RootName] {
        &self.settings
    }

    fn users(&self) -> &[UserName] {
        &self.users
    }
}

impl NixosHost {
    /// Returns whether the host's selections place a tree-relative `src` on it.
    ///
    /// Pure in the declaration and the path, so it answers for a file being
    /// sealed for the first time, before any lock has walked it.
    pub(crate) fn places(&self, src: &Path) -> bool {
        self.selected().any(|selected| {
            let unit = Path::new(selected.root.as_str()).join(selected.name.as_str());
            tree::tree_of(&unit, src)
                .is_some_and(|(tree, _)| places(selected.root, tree, !selected.carriers.is_empty()))
        })
    }
}

/// `[embedded]`, the reserved category: hosts that run mesh and runtime on a
/// fixed image.
///
/// An embedded host selects no features, settings or users, because it has no
/// NixOS to configure.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Embedded {
    #[serde(default)]
    hosts: BTreeMap<Name, EmbeddedHost>,
}

/// One embedded host.
///
/// `architecture` is free text (`xtensa` has no system to derive). The fields
/// are the parse's own validation: the reserved category is held to its
/// grammar, and nothing reads it.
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

/// Returns the first name that appears twice.
fn first_duplicate<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = std::collections::BTreeSet::new();
    names.into_iter().find(|name| !seen.insert(*name))
}

impl Manifest {
    /// Reads the declaration in `dir`, the cluster directory.
    pub(crate) fn read(dir: &Path) -> Result<Self> {
        let path = dir.join(MANIFEST);
        let text = fs_err::read_to_string(&path)?;
        Manifest::parse(&path, &text)
    }

    fn parse(path: &Path, text: &str) -> Result<Self> {
        let manifest: Manifest = toml::from_str(text).map_err(|source| Error::Toml {
            path: path.to_owned(),
            source,
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Returns each service the declaration runs, with its hosts.
    fn declared_services(&self) -> impl Iterator<Item = (service::Service, &[Name])> {
        service::Service::ALL
            .into_iter()
            .filter_map(|service| self.cluster.services.hosts(service).map(|h| (service, h)))
    }

    /// Holds the invariants the types cannot express alone: relations between
    /// fields.
    fn validate(&self) -> Result<()> {
        if self.apps.is_some() {
            return Err(Error::declared("[apps] is not implemented"));
        }
        if self.cluster.app_services.is_some() {
            return Err(Error::declared("[cluster.app-services] is not implemented"));
        }
        if self.cluster.relay.is_some() {
            return Err(Error::declared("[cluster] relay is not implemented"));
        }
        if self.cluster.nixpkgs.trim().is_empty() {
            return Err(Error::declared(
                "expected a nixpkgs branch in [cluster], found an empty value",
            ));
        }
        if self.cluster.repo.trim().is_empty() {
            return Err(Error::declared(
                "expected a data repo git url in [cluster], found an empty value",
            ));
        }
        if self.nixos.hosts.is_empty() && self.embedded.hosts.is_empty() {
            return Err(Error::declared(
                "expected at least one host in cluster.toml, found none",
            ));
        }
        if let Some(name) = self.nixos.hosts.keys().find_map(|h| {
            self.embedded
                .hosts
                .contains_key(h.as_str())
                .then_some(h.as_str())
        }) {
            return Err(Error::declared(format!(
                "expected `{name}` in one host table, found it in both [nixos.hosts] and \
                 [embedded.hosts]"
            )));
        }
        if let Some(object) = &self.cluster.services.object {
            if object.grace_days == 0 {
                return Err(Error::declared(
                    "expected [cluster.services.object] `grace-days` above 0, found 0",
                ));
            }
            if object.grace_days > GRACE_DAYS_MAX {
                return Err(Error::declared(format!(
                    "expected [cluster.services.object] `grace-days` of at most \
                     {GRACE_DAYS_MAX}, found {}",
                    object.grace_days
                )));
            }
        }
        for (service, hosts) in self.declared_services() {
            if hosts.is_empty() {
                return Err(Error::declared(format!(
                    "expected at least one host for service `{service}`, found none"
                )));
            }
            if !service.replicated() && hosts.len() > 1 {
                return Err(Error::declared(format!(
                    "multiple hosts for {service} is not implemented, found {} hosts",
                    hosts.len()
                )));
            }
            if let Some(dup) = first_duplicate(hosts.iter().map(Name::as_str)) {
                return Err(Error::declared(format!(
                    "expected each host once for service `{service}`, found `{dup}` twice"
                )));
            }
            for host in hosts {
                if !self.nixos.hosts.contains_key(host.as_str()) {
                    return Err(Error::declared(format!(
                        "service `{service}` names host `{host}` and [nixos.hosts] declares no \
                         such host"
                    )));
                }
            }
        }
        for (host, decl) in &self.nixos.hosts {
            for root in Root::ALL {
                if let Some(dup) = first_duplicate(decl.names(root).map(RootName::as_str)) {
                    return Err(Error::declared(format!(
                        "host `{host}`: expected each name once in {root}, found `{dup}` twice"
                    )));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Provider;

    /// Parses a declaration as [`Manifest::read`] does, naming the file the
    /// grammar is written in.
    fn parse(text: &str) -> Result<Manifest> {
        Manifest::parse(Path::new(MANIFEST), text)
    }

    /// A refusal and its causes, as `tracing` renders one.
    fn chain(error: &Error) -> String {
        std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source())
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": ")
    }

    // The grammar's own example, in the 1.1 multi-line inline style the
    // cluster file is written in.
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
    fn grammar_parses_its_own_example() {
        let m = parse(CLUSTER).unwrap();
        assert_eq!(m.cluster.nixpkgs, "nixos-unstable");
        let host = &m.nixos.hosts["dev-3"];
        assert_eq!(host.architecture.linux_system(), "aarch64-linux");
        assert_eq!(host.location, Location::Metal);
        assert_eq!(host.settings, ["base".parse::<RootName>().unwrap()]);
        assert_eq!(m.cluster.services.object.as_ref().unwrap().grace_days, 30);
        assert_eq!(m.cluster.services.builder.as_ref().unwrap().cores, 4);
        let names: Vec<_> = m.declared_services().map(|(s, _)| s.as_str()).collect();
        assert_eq!(names, ["log", "object", "builder"]);
    }

    #[test]
    fn cloud_host_is_a_tagged_table() {
        let m = parse(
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
            other @ Location::Metal => panic!("parsed {other:?}"),
        }
        match &m.nixos.hosts["builder-1"].location {
            Location::Cloud { fields, .. } => assert_eq!(fields["disk-gb"], "100"),
            other @ Location::Metal => panic!("parsed {other:?}"),
        }
    }

    #[test]
    fn nested_feature_path_is_refused_by_the_named_group_rule() {
        let err = parse(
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
        let err = chain(&err);
        assert!(err.contains("a top-level selection name"), "{err}");
        assert!(err.contains("unnamed set"), "{err}");
    }

    // A declaration reaching for something unimplemented is answered
    // differently from a typo.
    #[test]
    fn reserved_slots_parse_and_refuse() {
        let refusal = |body: &str| {
            chain(
                &parse(&format!(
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
                .unwrap_err(),
            )
        };
        for (body, named) in [
            ("relay = \"default\"", "[cluster] relay is not implemented"),
            (
                "[cluster.app-services]\ndatabase = { hosts = [\"a\"] }",
                "[cluster.app-services] is not implemented",
            ),
            (
                "[apps.app-name]\nsource = \"github:012-dev/app-name\"\nhosts = [\"a\"]",
                "[apps] is not implemented",
            ),
        ] {
            let err = refusal(body);
            assert!(err.contains(named), "{err}");
            assert!(!err.contains("unknown field"), "{err}");
        }
    }

    #[test]
    fn derived_keys_are_not_declarations() {
        for key in [
            "persist = [\"/home/dyl\"]",
            "architecture = \"x86_64-linux\"",
        ] {
            assert!(
                parse(&format!(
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
    fn cluster_states_its_pin_and_its_remote() {
        let m = parse(CLUSTER).unwrap();
        assert_eq!(m.cluster.repo, "https://github.com/012-dev/fixture.git");
        for body in ["repo = \" \"", "nixpkgs = \"\""] {
            assert!(
                parse(&format!(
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

    // `[embedded.hosts]` is reserved: it parses, it validates, and nothing acts
    // on it. An embedded host selects nothing, because it has no NixOS to
    // configure.
    #[test]
    fn embedded_host_parses_and_selects_nothing() {
        let m = parse(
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

        let err = parse(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            repo = "https://github.com/012-dev/fixture.git"
            [embedded.hosts]
            esp32-1 = { location = "metal", architecture = "xtensa", features = ["shell"] }
            "#,
        )
        .unwrap_err();
        assert!(chain(&err).contains("features"), "{}", chain(&err));
    }

    // A root-owned file is placed by absolute path, which renders with root's
    // own ownership, so the declaration refuses the name where it is written.
    #[test]
    fn root_is_no_user_a_host_declares() {
        let err = chain(
            &parse(
                r#"
                [cluster]
                nixpkgs = "nixos-unstable"
                repo = "https://github.com/012-dev/fixture.git"
                [nixos.hosts.a]
                location = "metal"
                architecture = "aarch64"
                users = ["root"]
                "#,
            )
            .unwrap_err(),
        );
        assert!(err.contains("expected a user name, found `root`"), "{err}");
    }

    #[test]
    fn name_cannot_sit_in_both_categories() {
        let err = parse(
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
        assert!(chain(&err).contains("both"), "{}", chain(&err));
    }

    #[test]
    fn service_must_name_a_declared_host() {
        let err = parse(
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
        assert!(chain(&err).contains("ghost"), "{}", chain(&err));
    }

    #[test]
    fn singular_service_refuses_plurality_and_object_accepts_it() {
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
        let err = parse(&cluster(r#"log = { hosts = ["a", "b"] }"#)).unwrap_err();
        assert!(
            chain(&err).contains("multiple hosts for log"),
            "{}",
            chain(&err)
        );

        let m = parse(&cluster(
            r#"object = { hosts = ["a", "b"], grace-days = 30 }"#,
        ))
        .unwrap();
        let object = m.cluster.services.object.unwrap();
        assert_eq!(object.hosts.len(), 2);
        assert_eq!(object.grace_days, 30);
    }

    // The window is held to the arithmetic the collector performs. One it
    // cannot hold is refused where it is written.
    #[test]
    fn object_stores_retention_window_is_stated_and_bounded() {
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
            (
                r#"{ hosts = ["a"], grace-days = 0 }"#,
                "`grace-days` above 0, found 0",
            ),
            (r#"{ hosts = ["a"], grace-days = 3651 }"#, "at most 3650"),
            (
                r#"{ hosts = ["a"], grace-days = 4294967295 }"#,
                "at most 3650",
            ),
        ] {
            let err = chain(&parse(&cluster(object)).unwrap_err());
            assert!(err.contains(named), "{err}");
        }
        assert!(parse(&cluster(r#"{ hosts = ["a"], grace-days = 3650 }"#)).is_ok());
    }

    // A host's name becomes its `networking.hostName`, so the declaration
    // refuses anything but the DNS label `identity` holds it to.
    #[test]
    fn host_name_is_the_label_identity_holds_it_to() {
        let name = |host: &str| {
            parse(&format!(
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
        let err = chain(&name(&"a".repeat(64)).unwrap_err());
        assert!(err.contains("DNS label"), "{err}");
    }
}
