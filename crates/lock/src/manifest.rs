//! [`Manifest`]: `clusters/<name>/cluster.toml`, the declaration an operator writes, parsed and
//! held to the relations its grammar cannot state alone, with the infra directory it sits in.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use identity::Name;
use nix::{FileSystemObject, FlakeRef, Platform};
use serde::Deserialize;

use crate::app;
use crate::error::{Error, Result};
use crate::host::Declared;
use crate::role::Role;
use crate::tree::{self, Selections};

/// The file a cluster's declaration is written in.
pub(crate) const MANIFEST: &str = "cluster.toml";

/// The directory an infra directory holds its clusters in: a cluster is `<infra>/clusters/<name>`.
pub const CLUSTERS: &str = "clusters";

/// A cluster's declaration: `clusters/<name>/cluster.toml`, parsed, with the infra directory it
/// sits in as [`directory`](crate::directory) reads it.
///
/// It names the nixpkgs branch the hosts build from, where belmont is fetched from, the NixOS
/// release the hosts' state follows, each role with the hosts that hold it, each NixOS host with
/// its selections, and each app. [`Manifest::lock`] resolves it into a
/// [`Declaration`](crate::Declaration).
///
/// # Examples
///
/// ```no_run
/// use lock::Manifest;
///
/// let manifest = Manifest::open("infra/clusters/dev")?;
/// println!("{} fetches belmont from {}", manifest.name(), manifest.belmont());
/// # Ok::<(), lock::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// The infra directory the cluster sits in.
    pub(crate) infra: PathBuf,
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
    pub(crate) nixos: Nixos,
    #[serde(default)]
    pub(crate) apps: BTreeMap<Name, app::Declared>,
}

/// `[cluster]`: what holds for the whole cluster.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Cluster {
    /// The nixpkgs branch the hosts build from.
    pub(crate) nixpkgs: String,
    /// The flake reference belmont's commits are fetched from, without a revision.
    pub(crate) belmont: FlakeRef,
    /// The NixOS release the hosts' state follows, their `system.stateVersion`.
    pub(crate) state_version: String,
}

/// `[roles]`: the hosts that hold each role, by name. One host holds the log and at most one the
/// provisioner; object hosts are a set, and builders an ordered list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Roles {
    pub(crate) log: Name,
    #[serde(default)]
    pub(crate) provisioner: Option<Name>,
    #[serde(default)]
    pub(crate) object: BTreeSet<Name>,
    #[serde(default)]
    pub(crate) builder: Hosts,
}

impl Roles {
    /// Returns each role with each host that holds it, in the grammar's order.
    fn iter(&self) -> impl Iterator<Item = (Role, &Name)> {
        let log = std::iter::once((Role::Log, &self.log));
        let provisioner = self
            .provisioner
            .iter()
            .map(|host| (Role::Provisioner, host));
        let object = self.object.iter().map(|host| (Role::Object, host));
        let builder = self.builder.0.iter().map(|host| (Role::Builder, host));
        log.chain(provisioner).chain(object).chain(builder)
    }

    /// Returns the builder of a host on `platform`: the first builder whose own platform, as
    /// `platform_of` returns it, is `platform`, else the first builder.
    pub(crate) fn builder(
        &self,
        platform: Platform,
        platform_of: impl Fn(&Name) -> Platform,
    ) -> Option<&Name> {
        let builders = &self.builder.0;
        builders
            .iter()
            .find(|builder| platform_of(builder) == platform)
            .or(builders.first())
    }
}

/// Hosts named in order, each once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Vec<Name>")]
pub(crate) struct Hosts(pub(crate) Vec<Name>);

impl TryFrom<Vec<Name>> for Hosts {
    type Error = Error;

    fn try_from(hosts: Vec<Name>) -> Result<Self> {
        let mut seen = BTreeSet::new();
        if let Some(twice) = hosts.iter().find(|host| !seen.insert(*host)) {
            return Err(Error::declared(format!(
                "expected each host once, found `{twice}` twice"
            )));
        }
        Ok(Hosts(hosts))
    }
}

/// `[nixos]`: the NixOS hosts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Nixos {
    #[serde(default)]
    pub(crate) hosts: BTreeMap<Name, Declared>,
}

impl Document {
    /// Returns the nixpkgs flake reference of the declared branch.
    pub(crate) fn nixpkgs(&self) -> FlakeRef {
        FlakeRef::from(format!("github:NixOS/nixpkgs/{}", self.cluster.nixpkgs))
    }

    /// Returns every flake reference the declaration names: nixpkgs, belmont and each app's
    /// source.
    pub(crate) fn references(&self) -> impl Iterator<Item = FlakeRef> {
        [self.nixpkgs(), self.cluster.belmont.clone()]
            .into_iter()
            .chain(self.apps.values().map(|app| app.source.reference.clone()))
    }

    /// Returns the platform the host `name` builds for.
    ///
    /// # Panics
    ///
    /// Panics when the declaration holds no such host.
    pub(crate) fn platform(&self, name: &Name) -> Platform {
        self.nixos.hosts[name].architecture.platform()
    }

    /// Returns the roles `host` holds, in the grammar's order.
    pub(crate) fn held<'a>(&'a self, host: &'a Name) -> impl Iterator<Item = Role> + 'a {
        self.roles
            .iter()
            .filter(move |(_, holder)| *holder == host)
            .map(|(role, _)| role)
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
                    && self.roles.builder(*platform, |name| self.platform(name)) == Some(builder)
            })
            .collect()
    }

    /// Holds the relations the types cannot state alone.
    fn validate(&self) -> Result<()> {
        let branch = self.cluster.nixpkgs.as_str();
        let plain = !branch.is_empty()
            && branch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b));
        if !plain {
            return Err(Error::declared(format!(
                "expected a nixpkgs branch name in [cluster], of letters, digits, `.`, `_`, `-` \
                 and `/`, found `{branch}`"
            )));
        }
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
        for (app, declared) in &self.apps {
            if let Some(host) = declared.hosts.0.iter().find(|host| undeclared(host)) {
                return Err(Error::declared(format!(
                    "app `{app}` names host `{host}`, which [nixos.hosts] does not declare"
                )));
            }
        }
        for (host, declared) in &self.nixos.hosts {
            let mut seen = BTreeSet::new();
            if let Some(twice) = declared
                .selected()
                .find(|selected| !seen.insert((selected.root, selected.name)))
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
            infra,
            dir,
            name,
            document,
        })
    }

    /// Returns the cluster's name.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the flake reference belmont's commits are fetched from: the reference of the
    /// belmont pin [`Manifest::lock`] takes.
    #[must_use]
    pub fn belmont(&self) -> &FlakeRef {
        &self.document.cluster.belmont
    }

    /// Walks every selection the manifest's hosts name, once.
    pub(crate) fn walk(&self) -> Result<Selections> {
        let mut selections = Selections::default();
        for (host, declared) in &self.document.nixos.hosts {
            selections
                .walk(&self.directory, declared.selected())
                .map_err(|error| Error::declared(format!("host `{host}`: {error}")))?;
        }
        Ok(selections)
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

    // A declaration with `roles`, `apps`, and three hosts: `a` on aarch64, `b` and `c` on x86_64.
    fn with(roles: &str, apps: &str) -> String {
        format!(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            belmont = "github:012-dev/belmont"
            state-version = "26.11"
            [roles]
            {roles}
            [nixos.hosts.a]
            location = "metal"
            architecture = "aarch64"
            [nixos.hosts.b]
            location = "metal"
            architecture = "x86_64"
            [nixos.hosts.c]
            location = "metal"
            architecture = "x86_64"
            {apps}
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
               provisioner = "a"
               object = ["a", "b"]
               builder = ["b"]"#,
            "",
        ))
        .expect("the declaration");
        let held: Vec<_> = document.held(&name("a")).collect();
        assert_eq!(held, [Role::Log, Role::Provisioner, Role::Object]);
        for (roles, named) in [
            (
                r#"log = ["a", "b"]"#,
                "invalid type: sequence, expected a string",
            ),
            (r#"object = ["a"]"#, "missing field `log`"),
            (
                "log = \"a\"\nprovisioner = [\"a\"]",
                "invalid type: sequence, expected a string",
            ),
            (
                "log = \"a\"\nbuilder = [\"b\", \"b\"]",
                "expected each host once, found `b` twice",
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
            let refusal = chain(&parse(&with(roles, "")).expect_err(roles));
            assert!(refusal.contains(named), "{roles}: {refusal}");
        }
    }

    // A host is built by the first builder of its own platform, else by the first builder, which
    // then builds its platform under emulation.
    #[test]
    fn builder_is_the_first_of_the_hosts_platform() {
        let document = parse(&with("log = \"a\"\nbuilder = [\"b\", \"c\", \"a\"]", ""))
            .expect("the declaration");
        let builder = |host: &str| {
            let platform = document.platform(&name(host));
            document
                .roles
                .builder(platform, |name| document.platform(name))
                .cloned()
        };
        assert_eq!(builder("a"), Some(name("a")));
        assert_eq!(builder("c"), Some(name("b")));
        for host in ["a", "b", "c"] {
            assert!(document.emulated_systems(&name(host)).is_empty(), "{host}");
        }
        let document =
            parse(&with("log = \"a\"\nbuilder = [\"b\", \"c\"]", "")).expect("the declaration");
        assert_eq!(
            document.emulated_systems(&name("b")),
            BTreeSet::from([Platform::Aarch64Linux])
        );
        assert!(document.emulated_systems(&name("c")).is_empty());
        let document = parse(&with("log = \"a\"", "")).expect("the declaration");
        assert_eq!(
            document
                .roles
                .builder(Platform::X86_64Linux, |name| document.platform(name)),
            None
        );
    }

    #[test]
    fn apps_name_their_source_and_declared_hosts() {
        let document = parse(&with(
            "log = \"a\"",
            r#"[apps.status]
               source = "github:012-dev/belmont#status"
               hosts = ["a"]
               domain = "status.example.dev"
               [apps.notes]
               source = "github:012-dev/notes"
               hosts = ["a", "b"]"#,
        ))
        .expect("the declaration");
        let references: Vec<_> = document.references().map(|r| r.to_string()).collect();
        assert_eq!(
            references,
            [
                "github:NixOS/nixpkgs/nixos-unstable",
                "github:012-dev/belmont",
                "github:012-dev/notes",
                "github:012-dev/belmont",
            ]
        );
        for (apps, named) in [
            (
                "[apps.status]\nsource = \"github:012-dev/belmont#status\"\nhosts = [\"ghost\"]",
                "app `status` names host `ghost`, which [nixos.hosts] does not declare",
            ),
            (
                "[apps.status]\nsource = \"github:012-dev/belmont\"\nhosts = [\"a\"]\nport = 80",
                "unknown field `port`",
            ),
            (
                "[apps.Status]\nsource = \"github:012-dev/belmont\"\nhosts = [\"a\"]",
                "Status",
            ),
        ] {
            let refusal = chain(&parse(&with("log = \"a\"", apps)).expect_err(apps));
            assert!(refusal.contains(named), "{apps}: {refusal}");
        }
    }

    #[test]
    fn declaration_refuses_what_its_grammar_does_not_name() {
        let base = with("log = \"a\"", "");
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
                "a top-level selection name",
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
            ("nixos-unstable", "nixos unstable", "nixpkgs branch name"),
        ] {
            let text = base.replacen(from, to, 1);
            let refusal = chain(&parse(&text).expect_err(to));
            assert!(refusal.contains(named), "{to}: {refusal}");
        }
    }
}
