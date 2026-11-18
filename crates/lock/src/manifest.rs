//! [`Manifest`]: `clusters/<name>/cluster.toml`, the declaration its owner writes, parsed and
//! held to the relations its grammar cannot state alone, with the infra directory it sits in.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use identity::{Name, RelayUrl};
use nix::{FileSystemObject, FlakeRef, Platform};
use protocol::{Role, Roles};
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::host::Declared;
use crate::resolution::PinName;
use crate::tree::{self, Imports};

/// The file a cluster's declaration is written in.
pub(crate) const MANIFEST: &str = "cluster.toml";

/// The directory an infra directory holds its clusters in: a cluster is `<infra>/clusters/<name>`.
pub const CLUSTERS: &str = "clusters";

/// A cluster's declaration: `clusters/<name>/cluster.toml`, parsed, with the infra directory it
/// sits in as [`directory`](crate::directory) reads it.
///
/// It names the nixpkgs branch the hosts build from, the nix-darwin its darwin hosts compose
/// with, where belmont is fetched from, the NixOS release the NixOS hosts' state follows, the
/// relay its endpoints use when it runs one, each role with the hosts that hold it, and each
/// NixOS host and each darwin host with its imports.
/// [`Manifest::lock`] resolves it into a [`Declaration`](crate::Declaration).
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
    pub(crate) nixos: Hosts,
    #[serde(default)]
    pub(crate) darwin: Hosts,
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
/// own platform, as `platform_of` returns it, is `platform`, else the first builder.
pub(crate) fn builder(
    roles: &Roles,
    platform: Platform,
    platform_of: impl Fn(&Name) -> Platform,
) -> Option<&Name> {
    let builders = roles.builder();
    builders
        .iter()
        .find(|builder| platform_of(builder) == platform)
        .or(builders.first())
}

/// `[nixos]` or `[darwin]`: the hosts of one class.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hosts {
    #[serde(default)]
    pub(crate) hosts: BTreeMap<Name, Declared>,
}

impl Document {
    /// Returns every pin the declaration names, with its flake reference.
    pub(crate) fn pins(&self) -> impl Iterator<Item = (PinName, FlakeRef)> {
        let nix_darwin = self.cluster.nix_darwin.clone();
        std::iter::once((PinName::Nixpkgs, self.cluster.nixpkgs.clone()))
            .chain(nix_darwin.map(|reference| (PinName::NixDarwin, reference)))
            .chain([(PinName::Belmont, self.cluster.belmont.clone())])
    }

    /// Returns each host the declaration holds, of both classes, by name.
    fn hosts(&self) -> impl Iterator<Item = (&Name, &Declared)> {
        self.nixos.hosts.iter().chain(&self.darwin.hosts)
    }

    /// Returns the platform the NixOS host `name` builds for.
    ///
    /// # Panics
    ///
    /// Panics when the declaration holds no such NixOS host.
    pub(crate) fn platform(&self, name: &Name) -> Platform {
        self.nixos.hosts[name].architecture.platform()
    }

    /// Returns the platforms the builder `builder` builds for under emulation: those of the hosts
    /// assigned to it other than its own.
    pub(crate) fn emulated_systems(&self, builder: &Name) -> BTreeSet<Platform> {
        let own = self.platform(builder);
        self.nixos
            .hosts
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
        if self.nixos.hosts.is_empty() {
            return Err(Error::declared(
                "expected at least one host in [nixos.hosts], found none",
            ));
        }
        let undeclared = |host: &Name| !self.nixos.hosts.contains_key(host);
        if let Some((role, host)) = self.roles.iter().find(|(_, host)| undeclared(host)) {
            return Err(Error::declared(format!(
                "role `{role}` names host `{host}`, which [nixos.hosts] does not declare"
            )));
        }
        if let Some(host) = self.darwin.hosts.keys().find(|host| !undeclared(host)) {
            return Err(Error::declared(format!(
                "expected each host in one of [nixos.hosts] and [darwin.hosts], found `{host}` in \
                 both"
            )));
        }
        if let (None, Some(host)) = (&self.cluster.nix_darwin, self.darwin.hosts.keys().next()) {
            return Err(Error::declared(format!(
                "expected `nix-darwin` in [cluster], the nix-darwin that composes the darwin host \
                 `{host}`, found none"
            )));
        }
        if let Some(host) = self
            .darwin
            .hosts
            .iter()
            .find(|(_, host)| host.instance.is_some())
        {
            return Err(Error::declared(format!(
                "darwin host `{}`: expected an instance on a NixOS host alone, found one",
                host.0
            )));
        }
        for (host, declared) in &self.nixos.hosts {
            let held = self
                .roles
                .held(host)
                .find(|role| matches!(role, Role::Log | Role::Object));
            if let (Some(role), Some(_)) = (held, &declared.instance) {
                return Err(Error::declared(format!(
                    "host `{host}`: expected no instance on a host holding role `{role}`, found \
                     one; replacing or removing the instance deletes its disk, and with it the \
                     records the cluster's ownership of every provider resource is held in"
                )));
            }
        }
        for (host, declared) in self.hosts() {
            let mut seen = BTreeSet::new();
            if let Some(twice) = declared
                .imports()
                .find(|import| !seen.insert((import.root, import.name)))
            {
                return Err(Error::declared(format!(
                    "host `{host}`: expected each name once in {}, found `{}` twice",
                    twice.root, twice.name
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
            dir,
            name,
            document,
        })
    }

    /// Walks every directory the manifest's hosts import, once.
    pub(crate) fn walk(&self) -> Result<Imports> {
        let mut imports = Imports::default();
        for (host, declared) in self.document.hosts() {
            imports
                .walk(&self.directory, declared.imports())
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

    // A declaration with `roles` and three hosts: `a` on aarch64, `b` and `c` on x86_64.
    fn with(roles: &str) -> String {
        format!(
            r#"
            [cluster]
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
            belmont = "github:012-dev/belmont"
            state-version = "26.11"
            [roles]
            {roles}
            [nixos.hosts.a]
            architecture = "aarch64"
            [nixos.hosts.b]
            architecture = "x86_64"
            [nixos.hosts.c]
            architecture = "x86_64"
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
                "role `builder` names host `ghost`, which [nixos.hosts] does not declare",
            ),
            (
                "log = \"ghost\"",
                "role `log` names host `ghost`, which [nixos.hosts] does not declare",
            ),
            ("log = \"a\"\nstore = [\"a\"]", "unknown field `store`"),
        ] {
            let refusal = chain(&parse(&with(roles)).expect_err(roles));
            assert!(refusal.contains(named), "{roles}: {refusal}");
        }
    }

    // A role naming a darwin host is refused: the topology holds NixOS hosts alone.
    #[test]
    fn role_naming_a_darwin_host_is_refused() {
        let text = with("log = \"laptop\"").replacen(
            "state-version",
            "nix-darwin = \"github:nix-darwin/nix-darwin\"\n            state-version",
            1,
        ) + "[darwin.hosts.laptop]\narchitecture = \"aarch64\"\n";
        let refusal = chain(&parse(&text).expect_err("a darwin host holding the log"));
        assert!(
            refusal
                .contains("role `log` names host `laptop`, which [nixos.hosts] does not declare"),
            "{refusal}"
        );
    }

    // A host's name may begin with a digit, as a table's key and as a role's host.
    #[test]
    fn host_name_may_begin_with_a_digit() {
        let text = with("log = \"012\"").replacen("[nixos.hosts.a]", "[nixos.hosts.012]", 1);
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

    // A host that holds the log or an object store declares no instance, whichever is written
    // first: the role on a host with an instance, or an instance on the role's host.
    #[test]
    fn a_log_or_object_host_declares_no_instance() {
        let instance = "[nixos.hosts.b.instance.google]\nmachine-type = \"e2-micro\"\n\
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
                "architecture = \"aarch64\"",
                "architecture = \"aarch64\"\nfeatures = [\"shell/tmux\"]",
                "a top-level import name",
            ),
            (
                "architecture = \"aarch64\"",
                "architecture = \"aarch64\"\nusers = [\"root\"]",
                "other than `root`, found `root`",
            ),
            (
                "architecture = \"aarch64\"",
                "architecture = \"aarch64\"\nfeatures = [\"shell\", \"shell\"]",
                "expected each name once in features, found `shell` twice",
            ),
            ("[roles]", "[apps.status]\n[roles]", "unknown field `apps`"),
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
