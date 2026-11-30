//! [`Manifest`]: `clusters/<name>/cluster.toml`, the declaration its owner writes, parsed and
//! held to the relations its grammar cannot state alone, with the infra directory it sits in.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use identity::{Name, RelayUrl};
use nix::{FileSystemObject, FlakeRef, Platform};
use protocol::{Role, Roles};
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::host::{Class, Declared};
use crate::tree::{self, Imports};

/// The file a cluster's declaration is written in.
pub(crate) const MANIFEST: &str = "cluster.toml";

/// The directory an infra directory holds its clusters in: a cluster is `<infra>/clusters/<name>`.
pub const CLUSTERS: &str = "clusters";

/// A cluster's declaration: `clusters/<name>/cluster.toml`, parsed, with the infra directory it
/// sits in as [`directory`](crate::directory) reads it.
///
/// It names the nixpkgs the hosts build from, the nix-darwin its darwin hosts compose with,
/// where belmont is fetched from, the NixOS release the NixOS hosts' state follows, the relay its
/// endpoints use when it runs one, each role with the hosts that hold it, and each host with its
/// platform, the bundles of `modules/` it lists, and its users. [`Manifest::flake`] derives and
/// locks its inputs, and [`Manifest::lock`] resolves it into a
/// [`Declaration`](crate::Declaration).
///
/// # Examples
///
/// ```no_run
/// use lock::Manifest;
///
/// let manifest = Manifest::open("infra/clusters/dev")?;
/// # Ok::<(), lock::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// The cluster's directory, `<infra>/clusters/<name>`.
    pub(crate) dir: PathBuf,
    /// The infra directory on disk.
    pub(crate) infra: PathBuf,
    /// The cluster's name: its directory's.
    pub(crate) name: Name,
    /// `cluster.toml`, parsed.
    pub(crate) document: Document,
    /// The infra directory, less what its ignore files exclude.
    pub(crate) directory: FileSystemObject,
}

/// `cluster.toml` as written.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    pub(crate) cluster: Cluster,
    pub(crate) roles: Roles,
    #[serde(default)]
    pub(crate) hosts: BTreeMap<Name, Declared>,
}

/// `[cluster]`: what holds for the whole cluster.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Cluster {
    /// The flake reference of the nixpkgs the hosts build from.
    pub(crate) nixpkgs: FlakeRef,
    /// The flake reference of the nix-darwin the darwin hosts compose with.
    pub(crate) nix_darwin: Option<FlakeRef>,
    /// The flake reference belmont's commits are fetched from, without a revision.
    pub(crate) belmont: FlakeRef,
    /// The NixOS release the NixOS hosts' state follows, their `system.stateVersion`.
    pub(crate) state_version: String,
    /// The URL of the relay the cluster's endpoints use; n0's relays without it.
    pub(crate) relay: Option<RelayUrl>,
}

/// Returns the builder of a host on `platform` among `roles`' builders: the first builder whose
/// own platform, as `platform_of` returns it, is `platform`; else, for a NixOS host, the first
/// NixOS builder, which builds the platform under emulation. A darwin host is built by a builder
/// of its own platform alone.
pub(crate) fn builder(
    roles: &Roles,
    platform: Platform,
    platform_of: impl Fn(&Name) -> Platform,
) -> Option<&Name> {
    let builders = roles.builder();
    let emulates = |builder: &&Name| {
        Class::from(platform) == Class::Nixos && Class::from(platform_of(builder)) == Class::Nixos
    };
    builders
        .iter()
        .find(|builder| platform_of(builder) == platform)
        .or_else(|| builders.iter().find(emulates))
}

impl Document {
    /// Returns the platform the host `name` builds for: its `system`, or for a guest its
    /// hypervisor's architecture on Linux.
    ///
    /// # Panics
    ///
    /// Panics when the declaration holds no such host, which [`Document::validate`] holds for
    /// every role and every hypervisor.
    pub(crate) fn platform(&self, name: &Name) -> Platform {
        let host = &self.hosts[name];
        match (&host.system, &host.guest) {
            (Some(system), _) => *system,
            (None, Some(guest)) => self.platform(&guest.hypervisor).linux(),
            (None, None) => unreachable!("a host states `system` or is a guest"),
        }
    }

    /// Returns the platforms the builder `builder` builds for under emulation: those of the hosts
    /// assigned to it other than its own.
    pub(crate) fn emulated_systems(&self, builder: &Name) -> BTreeSet<Platform> {
        let own = self.platform(builder);
        self.hosts
            .keys()
            .map(|host| self.platform(host))
            .filter(|platform| {
                *platform != own
                    && self::builder(&self.roles, *platform, |name| self.platform(name))
                        == Some(builder)
            })
            .collect()
    }

    /// Holds the relations the types cannot state alone.
    fn validate(&self) -> Result<()> {
        if let Some((role, host)) = self
            .roles
            .iter()
            .find(|(_, host)| !self.hosts.contains_key(*host))
        {
            return Err(Error::declared(format!(
                "role `{role}` names host `{host}`, which [hosts] does not declare"
            )));
        }
        for (host, declared) in &self.hosts {
            let Some(guest) = &declared.guest else {
                continue;
            };
            let hypervisor = &guest.hypervisor;
            let darwin = self
                .hosts
                .get(hypervisor)
                .and_then(|declared| declared.system)
                .is_some_and(Platform::is_darwin);
            if !darwin {
                return Err(Error::declared(format!(
                    "host `{host}`: expected its hypervisor to be a darwin host the cluster \
                     declares, found `{hypervisor}`"
                )));
            }
            if declared.instance.is_some() {
                return Err(Error::declared(format!(
                    "host `{host}`: expected one machine, an instance or a hypervisor, found both"
                )));
            }
        }
        let darwin = self
            .hosts
            .iter()
            .find(|(name, _)| Class::from(self.platform(name)) == Class::Darwin);
        if let (None, Some((host, _))) = (&self.cluster.nix_darwin, darwin) {
            return Err(Error::declared(format!(
                "expected `nix-darwin` in [cluster], the nix-darwin that composes the darwin host \
                 `{host}`, found none"
            )));
        }
        for (host, declared) in &self.hosts {
            if declared.instance.is_none() {
                continue;
            }
            if Class::from(self.platform(host)) == Class::Darwin {
                return Err(Error::declared(format!(
                    "host `{host}`: expected an instance on a NixOS host alone, found one on a \
                     darwin host"
                )));
            }
            let held = self
                .roles
                .held(host)
                .find(|role| matches!(role, Role::Log | Role::Object));
            if let Some(role) = held {
                return Err(Error::declared(format!(
                    "host `{host}`: expected no instance on a host holding role `{role}`, found \
                     one; replacing or removing the instance deletes its disk, and with it the \
                     records the cluster's ownership of every provider resource is held in"
                )));
            }
        }
        for (host, declared) in &self.hosts {
            let bundles = declared
                .modules
                .iter()
                .map(|name| ("modules", name.as_str()));
            let users = declared.users.iter().map(|user| ("users", user.as_str()));
            let mut seen = BTreeSet::new();
            if let Some((key, twice)) = bundles.chain(users).find(|named| !seen.insert(*named)) {
                return Err(Error::declared(format!(
                    "host `{host}`: expected each name once in {key}, found `{twice}` twice"
                )));
            }
        }
        Ok(())
    }

    /// Parses `text` as `cluster.toml`, read at `path`, and holds its relations.
    fn parse(text: &str, path: &Path) -> Result<Self> {
        let document: Document = toml::from_str(text).map_err(|source| Error::Toml {
            path: path.to_owned(),
            source,
        })?;
        document.validate()?;
        Ok(document)
    }
}

impl Manifest {
    /// Returns `[cluster] belmont`: where belmont's commits are fetched from, without a revision.
    #[must_use]
    pub fn belmont(&self) -> &FlakeRef {
        &self.document.cluster.belmont
    }

    /// Reads the declaration of the cluster at `dir`, which is `<infra>/clusters/<name>`, and the
    /// infra directory it sits in.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Ignore`] when the directory or `cluster.toml` fails to read,
    /// [`Error::Declared`] when the directory is no cluster's, holds a file of another kind than a
    /// regular file, a link or a directory, or the declaration's relations fail to hold, and
    /// [`Error::Toml`] when the document breaks the grammar.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = fs_err::canonicalize(dir.as_ref())?;
        let path = dir.join(MANIFEST);
        let infra = dir
            .parent()
            .filter(|parent| parent.file_name().is_some_and(|name| name == CLUSTERS))
            .and_then(Path::parent)
            .ok_or_else(|| {
                Error::declared(format!(
                    "expected a cluster at <infra>/{CLUSTERS}/<name>, found {}",
                    dir.display()
                ))
            })?
            .to_owned();
        let name: Name = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .parse()
            .map_err(|error| {
                Error::declared(format!("the cluster at {}: {error}", dir.display()))
            })?;
        let document = Document::parse(&fs_err::read_to_string(&path)?, &path)?;
        Ok(Manifest {
            directory: tree::directory(&infra)?,
            infra,
            dir,
            name,
            document,
        })
    }

    /// Walks every directory the manifest's hosts import, once, after holding `hosts/` and
    /// `modules/` to what a host imports.
    pub(crate) fn walk(&self) -> Result<Imports> {
        let document = &self.document;
        let classes: BTreeMap<&str, Class> = document
            .hosts
            .keys()
            .map(|host| (host.as_str(), Class::from(document.platform(host))))
            .collect();
        tree::layout(&self.directory, &classes)?;
        let names = classes.keys().copied().collect();
        let mut imports = Imports::default();
        for (host, declared) in &document.hosts {
            imports
                .walk(
                    &self.directory,
                    declared.imports(host, classes[host.as_str()]),
                    &names,
                )
                .map_err(|error| Error::declared(format!("host `{host}`: {error}")))?;
        }
        Ok(imports)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Document> {
        Document::parse(text, Path::new(MANIFEST))
    }

    // A refusal and its causes, as `tracing` renders one.
    fn chain(error: &Error) -> String {
        std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source())
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": ")
    }

    // A declaration with `roles` and three NixOS hosts: `a` on aarch64, `b` and `c` on x86_64.
    fn with(roles: &str) -> String {
        format!(
            r#"
            [cluster]
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
            belmont = "github:012-dev/belmont"
            state-version = "26.11"
            [roles]
            {roles}
            [hosts.a]
            system = "aarch64-linux"
            [hosts.b]
            system = "x86_64-linux"
            [hosts.c]
            system = "x86_64-linux"
            "#
        )
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    #[test]
    fn roles_name_their_hosts_and_hold_to_their_cardinality() {
        let document = parse(&with(
            r#"log = "a"
               object = ["a", "b"]
               builder = ["b"]"#,
        ))
        .expect("the declaration");
        let held = |host| document.roles.held(&name(host)).collect::<Vec<_>>();
        assert_eq!(held("a"), [Role::Log, Role::Object]);
        assert_eq!(held("b"), [Role::Object, Role::Builder]);
        for (roles, named) in [
            (
                r#"log = ["a", "b"]"#,
                "invalid type: sequence, expected a string",
            ),
            (r#"object = ["a"]"#, "missing field `log`"),
            (
                "log = \"a\"\nbuilder = [\"b\", \"b\"]",
                "expected role `builder` to name each host once, found `b` twice",
            ),
            (
                "log = \"a\"\nbuilder = [\"ghost\"]",
                "role `builder` names host `ghost`, which [hosts] does not declare",
            ),
            (
                "log = \"ghost\"",
                "role `log` names host `ghost`, which [hosts] does not declare",
            ),
            ("log = \"a\"\nstore = [\"a\"]", "unknown field `store`"),
        ] {
            let refusal = chain(&parse(&with(roles)).expect_err(roles));
            assert!(refusal.contains(named), "{roles}: {refusal}");
        }
    }

    // `with` and a darwin host `laptop` on aarch64, with the nix-darwin that composes it.
    fn with_darwin(roles: &str) -> String {
        with(roles).replacen(
            "state-version",
            "nix-darwin = \"github:nix-darwin/nix-darwin\"\n            state-version",
            1,
        ) + "[hosts.laptop]\nsystem = \"aarch64-darwin\"\n"
    }

    // A darwin host holds roles as a NixOS host does, and its system decides its class.
    #[test]
    fn darwin_host_holds_roles() {
        let document = parse(&with_darwin(
            "log = \"laptop\"\nobject = [\"laptop\"]\nbuilder = [\"laptop\", \"a\"]",
        ))
        .expect("a darwin host holding the log");
        let held = document.roles.held(&name("laptop")).collect::<Vec<_>>();
        assert_eq!(held, [Role::Log, Role::Object, Role::Builder]);
        assert_eq!(document.platform(&name("laptop")), Platform::Aarch64Darwin);
        let refusal = chain(
            &parse(&with_darwin("log = \"a\"").replacen(
                "nix-darwin = \"github:nix-darwin/nix-darwin\"\n",
                "",
                1,
            ))
            .expect_err("no nix-darwin"),
        );
        assert!(
            refusal.contains("expected `nix-darwin` in [cluster]") && refusal.contains("`laptop`"),
            "{refusal}"
        );
    }

    // A builder builds its own platform. A NixOS builder builds another Linux platform under
    // emulation; a darwin host is built by a darwin builder of its platform alone, and a darwin
    // builder emulates nothing.
    #[test]
    fn darwin_builder_builds_its_own_platform_alone() {
        let assigned = |document: &Document, host: &str| {
            let platform = document.platform(&name(host));
            builder(&document.roles, platform, |name| document.platform(name)).cloned()
        };
        let document = parse(&with_darwin(
            "log = \"laptop\"\nbuilder = [\"laptop\", \"a\"]",
        ))
        .expect("the declaration");
        assert_eq!(assigned(&document, "laptop"), Some(name("laptop")));
        assert_eq!(assigned(&document, "a"), Some(name("a")));
        assert_eq!(assigned(&document, "b"), Some(name("a")));
        assert!(document.emulated_systems(&name("laptop")).is_empty());
        assert_eq!(
            document.emulated_systems(&name("a")),
            BTreeSet::from([Platform::X86_64Linux])
        );
        let document = parse(&with_darwin("log = \"laptop\"\nbuilder = [\"laptop\"]"))
            .expect("the declaration");
        assert_eq!(assigned(&document, "b"), None);
        let document =
            parse(&with_darwin("log = \"a\"\nbuilder = [\"a\"]")).expect("the declaration");
        assert_eq!(assigned(&document, "laptop"), None);
        assert!(
            !document
                .emulated_systems(&name("a"))
                .contains(&Platform::Aarch64Darwin)
        );
    }

    // A guest states its hypervisor, memory and disk together, and its shares, and no system: it
    // runs its darwin hypervisor's architecture on Linux.
    #[test]
    fn guest_takes_its_hypervisors_architecture_on_linux() {
        let guest =
            |keys: &str| with_darwin("log = \"laptop\"") + &format!("[hosts.dev]\n{keys}\n");
        let document = parse(&guest(
            "hypervisor = \"laptop\"\nmemory = \"12GiB\"\ndisk = \"64GiB\"\n\
             shares = [\"code\", \"notes/work\"]",
        ))
        .expect("a guest of the darwin host");
        assert_eq!(document.platform(&name("dev")), Platform::Aarch64Linux);
        let declared = &document.hosts[&name("dev")];
        let declared = declared.guest.as_ref().expect("a guest");
        assert_eq!(declared.hypervisor, name("laptop"));
        assert_eq!(declared.memory.as_u64(), 12 << 30);
        assert_eq!(declared.disk.as_u64(), 64 << 30);
        let shares: Vec<_> = declared.shares.iter().map(|share| share.as_str()).collect();
        assert_eq!(shares, ["code", "notes/work"]);
        for (keys, named) in [
            (
                "hypervisor = \"laptop\"\nmemory = \"12GiB\"",
                "expected `hypervisor`, `memory` and `disk` together, found `hypervisor` and \
                 `memory` alone",
            ),
            (
                "system = \"aarch64-linux\"\ndisk = \"64GiB\"",
                "expected `hypervisor`, `memory` and `disk` together, found `disk` alone",
            ),
            (
                "system = \"aarch64-linux\"\nhypervisor = \"laptop\"\nmemory = \"1GiB\"\n\
                 disk = \"1GiB\"",
                "expected no `system` on a guest",
            ),
            ("users = []", "expected `system`, the host's platform"),
            (
                "system = \"aarch64-linux\"\nshares = [\"code\"]",
                "expected `shares` on a guest alone",
            ),
            (
                "hypervisor = \"laptop\"\nmemory = \"1GiB\"\ndisk = \"1GiB\"\nshares = [\"../etc\"]",
                "a relative path of plain components",
            ),
            (
                "hypervisor = \"laptop\"\nmemory = \"1GiB\"\ndisk = \"1GiB\"\nshares = [\"/etc\"]",
                "a relative path of plain components",
            ),
            (
                "hypervisor = \"dev\"\nmemory = \"1GiB\"\ndisk = \"1GiB\"",
                "expected its hypervisor to be a darwin host the cluster declares, found `dev`",
            ),
            (
                "hypervisor = \"ghost\"\nmemory = \"1GiB\"\ndisk = \"1GiB\"",
                "expected its hypervisor to be a darwin host the cluster declares, found `ghost`",
            ),
            (
                "hypervisor = \"a\"\nmemory = \"1GiB\"\ndisk = \"1GiB\"",
                "expected its hypervisor to be a darwin host the cluster declares, found `a`",
            ),
            (
                "hypervisor = \"laptop\"\nmemory = \"1GiB\"\ndisk = \"1GiB\"\n\
                 [hosts.dev.instance.google]\nmachine-type = \"e2-micro\"\n\
                 zone = \"us-west1-b\"\nboot-disk-size = 10",
                "expected one machine, an instance or a hypervisor, found both",
            ),
        ] {
            let refusal = chain(&parse(&guest(keys)).expect_err(keys));
            assert!(refusal.contains(named), "{keys}: {refusal}");
        }
    }

    // A host's name may begin with a digit, as a table's key and as a role's host.
    #[test]
    fn host_name_may_begin_with_a_digit() {
        let text = with("log = \"012\"").replacen("[hosts.a]", "[hosts.012]", 1);
        let document = parse(&text).expect("the declaration");
        assert_eq!(*document.roles.log(), name("012"));
        assert_eq!(document.platform(&name("012")), Platform::Aarch64Linux);
    }

    // A host is built by the first builder of its own platform, else by the first builder, which
    // then builds its platform under emulation.
    #[test]
    fn builder_is_the_first_of_the_hosts_platform() {
        let document =
            parse(&with("log = \"a\"\nbuilder = [\"b\", \"c\", \"a\"]")).expect("the declaration");
        let assigned = |host: &str| {
            let platform = document.platform(&name(host));
            builder(&document.roles, platform, |name| document.platform(name)).cloned()
        };
        assert_eq!(assigned("a"), Some(name("a")));
        assert_eq!(assigned("c"), Some(name("b")));
        for host in ["a", "b", "c"] {
            assert!(document.emulated_systems(&name(host)).is_empty(), "{host}");
        }
        let document =
            parse(&with("log = \"a\"\nbuilder = [\"b\", \"c\"]")).expect("the declaration");
        assert_eq!(
            document.emulated_systems(&name("b")),
            BTreeSet::from([Platform::Aarch64Linux])
        );
        assert!(document.emulated_systems(&name("c")).is_empty());
        let document = parse(&with("log = \"a\"")).expect("the declaration");
        assert_eq!(
            builder(&document.roles, Platform::X86_64Linux, |name| {
                document.platform(name)
            }),
            None
        );
    }

    // A host that holds the log or an object store declares no instance, and a darwin host none
    // at all.
    #[test]
    fn instance_is_a_nixos_host_of_no_store_role() {
        let instance = "[hosts.b.instance.google]\nmachine-type = \"e2-micro\"\n\
                        zone = \"us-west1-b\"\nboot-disk-size = 10\n";
        let base = format!("{}{instance}", with("log = \"a\"\nobject = [\"c\"]"));
        parse(&base).expect("an instance on a host of no role");
        for (roles, role) in [
            ("log = \"b\"", "log"),
            ("log = \"a\"\nobject = [\"b\"]", "object"),
        ] {
            let text = format!("{}{instance}", with(roles));
            let refusal = chain(&parse(&text).expect_err(roles));
            assert!(
                refusal.contains(&format!(
                    "expected no instance on a host holding role `{role}`"
                )) && refusal.contains("ownership"),
                "{roles}: {refusal}"
            );
        }
        let darwin = with_darwin("log = \"a\"")
            + "[hosts.laptop.instance.google]\nmachine-type = \"e2-micro\"\n\
               zone = \"us-west1-b\"\nboot-disk-size = 10\n";
        let refusal = chain(&parse(&darwin).expect_err("an instance on a darwin host"));
        assert!(
            refusal.contains("expected an instance on a NixOS host alone"),
            "{refusal}"
        );
    }

    #[test]
    fn declaration_refuses_what_its_grammar_does_not_name() {
        let base = with("log = \"a\"");
        for (from, to, named) in [
            (
                "state-version",
                "repositories = 1\nstate-version",
                "unknown field `repositories`",
            ),
            (
                "belmont = \"github:012-dev/belmont\"",
                "",
                "missing field `belmont`",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nmodules = [\"apps/alt\"]",
                "a bundle's name, a directory of modules/",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nusers = [\"root\"]",
                "other than `root`, found `root`",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nmodules = [\"shell\", \"shell\"]",
                "expected each name once in modules, found `shell` twice",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nusers = [\"dyl\", \"dyl\"]",
                "expected each name once in users, found `dyl` twice",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nprograms = [\"shell\"]",
                "unknown field `programs`",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nsettings = [\"base\"]",
                "unknown field `settings`",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"riscv64-linux\"",
                "`aarch64-darwin`",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nfeatures = [\"shell\"]",
                "unknown field `features`",
            ),
            (
                "[roles]",
                "[nixos.hosts.d]\n[roles]",
                "unknown field `nixos`",
            ),
            (
                "state-version",
                "relay = \"relay.example.org\"\nstate-version",
                "relative URL without a base",
            ),
        ] {
            let text = base.replacen(from, to, 1);
            let refusal = chain(&parse(&text).expect_err(to));
            assert!(refusal.contains(named), "{to}: {refusal}");
        }
    }

    // `[cluster] relay` is a URL, and a declaration without the key declares no relay.
    #[test]
    fn relay_is_an_optional_url() {
        let base = with("log = \"a\"");
        assert_eq!(parse(&base).expect("the declaration").cluster.relay, None);
        let text = base.replacen(
            "state-version",
            "relay = \"https://relay.example.org\"\nstate-version",
            1,
        );
        let relay = parse(&text).expect("the declaration").cluster.relay;
        let relay = relay.as_ref().map(|relay| relay.as_str());
        assert_eq!(relay, Some("https://relay.example.org/"));
    }
}
