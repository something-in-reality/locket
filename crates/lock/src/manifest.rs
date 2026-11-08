//! [`Manifest`]: `clusters/<name>/cluster.toml`, the declaration an operator writes, parsed and
//! held to the relations its grammar cannot state alone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use identity::Name;
use nix::Platform;
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::host::Declared;
use crate::remote::{Remote, Repositories};
use crate::role::Role;

/// The file a cluster's declaration is written in.
pub(crate) const MANIFEST: &str = "cluster.toml";

/// The directory a data repository holds its clusters in: a cluster is
/// `<repository>/clusters/<name>`.
pub const CLUSTERS: &str = "clusters";

/// A cluster's declaration: `clusters/<name>/cluster.toml`, parsed.
///
/// It names the nixpkgs branch the hosts build from and the NixOS release their state follows,
/// the repositories the cluster depends on, each role with the hosts that hold it, and each NixOS
/// host with its selections. [`Manifest::lock`] resolves it into a
/// [`Declaration`](crate::Declaration).
///
/// # Examples
///
/// ```no_run
/// use lock::Manifest;
///
/// let manifest = Manifest::open("infra/clusters/dev")?;
/// println!("{} builds from nixpkgs {}", manifest.name(), manifest.nixpkgs());
/// # Ok::<(), lock::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// The data repository the cluster sits in.
    pub(crate) repository: PathBuf,
    /// The cluster's directory, `<repository>/clusters/<name>`.
    pub(crate) dir: PathBuf,
    /// The cluster's name: its directory's.
    pub(crate) name: Name,
    /// `cluster.toml`, parsed.
    pub(crate) document: Document,
}

/// `cluster.toml` as written.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    pub(crate) cluster: Cluster,
    pub(crate) repositories: Repositories<Remote>,
    #[serde(default)]
    pub(crate) roles: Roles,
    #[serde(default)]
    pub(crate) nixos: Nixos,
}

/// `[cluster]`: what holds for the whole cluster.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Cluster {
    /// The nixpkgs branch the hosts build from, which the lock pins to a revision.
    pub(crate) nixpkgs: String,
    /// The NixOS release the hosts' state follows, their `system.stateVersion`.
    pub(crate) state_version: String,
}

/// `[roles]`: the hosts that hold each role, by name. The log and the builder hold one host each,
/// and object hosts are replicas.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "BTreeMap<Role, Hosts>")]
pub(crate) struct Roles {
    log: Option<Name>,
    object: Vec<Name>,
    builder: Option<Name>,
}

impl Roles {
    /// Returns each role with each host that holds it, in the grammar's order.
    fn iter(&self) -> impl Iterator<Item = (Role, &Name)> {
        let log = self.log.iter().map(|host| (Role::Log, host));
        let object = self.object.iter().map(|host| (Role::Object, host));
        let builder = self.builder.iter().map(|host| (Role::Builder, host));
        log.chain(object).chain(builder)
    }
}

impl TryFrom<BTreeMap<Role, Hosts>> for Roles {
    type Error = Error;

    /// Takes each role's hosts, refusing more than one host for the log or the builder.
    fn try_from(declared: BTreeMap<Role, Hosts>) -> Result<Self> {
        let one = |role: Role, hosts: Vec<Name>| {
            let count = hosts.len();
            <[Name; 1]>::try_from(hosts)
                .map(|[host]| Some(host))
                .map_err(|_| {
                    Error::declared(format!(
                        "expected one host for role `{role}`, found {count}"
                    ))
                })
        };
        let mut roles = Roles::default();
        for (role, Hosts(hosts)) in declared {
            match role {
                Role::Log => roles.log = one(role, hosts)?,
                Role::Object => roles.object = hosts,
                Role::Builder => roles.builder = one(role, hosts)?,
            }
        }
        Ok(roles)
    }
}

/// The hosts that hold a role: at least one, each once.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Vec<Name>")]
pub(crate) struct Hosts(Vec<Name>);

impl TryFrom<Vec<Name>> for Hosts {
    type Error = Error;

    fn try_from(hosts: Vec<Name>) -> Result<Self> {
        if hosts.is_empty() {
            return Err(Error::declared("expected at least one host, found none"));
        }
        if let Some(twice) = first_duplicate(hosts.iter().map(Name::as_str)) {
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
    /// Returns every platform the cluster's hosts build for.
    pub(crate) fn platforms(&self) -> BTreeSet<Platform> {
        self.nixos
            .hosts
            .values()
            .map(|declared| declared.architecture.platform())
            .collect()
    }

    /// Returns the roles `host` holds, in the grammar's order.
    pub(crate) fn held<'a>(&'a self, host: &'a Name) -> impl Iterator<Item = Role> + 'a {
        self.roles
            .iter()
            .filter(move |(_, holder)| *holder == host)
            .map(|(role, _)| role)
    }

    /// Holds the relations the types cannot state alone.
    fn validate(&self) -> Result<()> {
        let branch = self.cluster.nixpkgs.as_str();
        if gix::validate::reference::name_partial(branch.into()).is_err() || branch.contains('#') {
            return Err(Error::declared(format!(
                "expected a nixpkgs branch name in [cluster], a git branch name without the `#` a \
                 flake reference reserves, found `{branch}`"
            )));
        }
        if self.nixos.hosts.is_empty() {
            return Err(Error::declared(
                "expected at least one host in [nixos.hosts], found none",
            ));
        }
        if let Some((role, host)) = self
            .roles
            .iter()
            .find(|(_, host)| !self.nixos.hosts.contains_key(*host))
        {
            return Err(Error::declared(format!(
                "role `{role}` names host `{host}`, which [nixos.hosts] does not declare"
            )));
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
}

impl Manifest {
    /// Reads the declaration of the cluster at `dir`, which is `<repository>/clusters/<name>`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the directory or `cluster.toml` fails to read, [`Error::Declared`] when
    /// the directory is no cluster's or the declaration's relations fail to hold, and
    /// [`Error::Toml`] when the document breaks the grammar.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = fs_err::canonicalize(dir.as_ref())?;
        let path = dir.join(MANIFEST);
        let repository = dir
            .parent()
            .filter(|parent| parent.file_name().is_some_and(|name| name == CLUSTERS))
            .and_then(Path::parent)
            .ok_or_else(|| {
                Error::declared(format!(
                    "expected a cluster at <repository>/{CLUSTERS}/<name>, found {}",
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
        let text = fs_err::read_to_string(&path)?;
        let document: Document = toml::from_str(&text).map_err(|source| Error::Toml {
            path: path.clone(),
            source,
        })?;
        document.validate()?;
        Ok(Manifest {
            repository,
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

    /// Returns the nixpkgs branch the cluster declares.
    #[must_use]
    pub fn nixpkgs(&self) -> &str {
        &self.document.cluster.nixpkgs
    }
}

/// Returns the first name that appears twice.
fn first_duplicate<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = BTreeSet::new();
    names.into_iter().find(|name| !seen.insert(*name))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parses a declaration as `Manifest::open` does, and holds its relations.
    fn parse(text: &str) -> Result<Document> {
        let document: Document = toml::from_str(text).map_err(|source| Error::Toml {
            path: MANIFEST.into(),
            source,
        })?;
        document.validate()?;
        Ok(document)
    }

    // A refusal and its causes, as `tracing` renders one.
    fn chain(error: &Error) -> String {
        std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source())
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": ")
    }

    const REPOSITORIES: &str = r#"
        [repositories.infra]
        url = "git@github.com:012-dev/infra.git"
        host-key = "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"

        [repositories.belmont]
        url = "git@github.com:012-dev/belmont.git"
        host-key = "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
    "#;

    // A declaration with `roles` and two hosts `a` and `b`.
    fn with_roles(roles: &str) -> String {
        format!(
            r#"
            [cluster]
            nixpkgs = "nixos-unstable"
            state-version = "26.11"
            {REPOSITORIES}
            [roles]
            {roles}
            [nixos.hosts.a]
            location = "metal"
            architecture = "aarch64"
            [nixos.hosts.b]
            location = "metal"
            architecture = "x86_64"
            "#
        )
    }

    #[test]
    fn roles_name_their_hosts_and_hold_to_their_counts() {
        let document = parse(&with_roles(
            r#"log = ["a"]
               object = ["a", "b"]
               builder = ["b"]"#,
        ))
        .expect("the declaration");
        let a = "a".parse().expect("a name");
        let held: Vec<_> = document.held(&a).collect();
        assert_eq!(held, [Role::Log, Role::Object]);
        for (roles, named) in [
            (
                r#"log = ["a", "b"]"#,
                "expected one host for role `log`, found 2",
            ),
            (r"log = []", "expected at least one host, found none"),
            (
                r#"object = ["a", "a"]"#,
                "expected each host once, found `a` twice",
            ),
            (r#"builder = ["ghost"]"#, "names host `ghost`"),
            (
                r#"provisioner = ["a"]"#,
                "expected a role: `log`, `object` or `builder`, found `provisioner`",
            ),
            (
                r#"log = { hosts = ["a"] }"#,
                "invalid type: map, expected a sequence",
            ),
        ] {
            let refusal = chain(&parse(&with_roles(roles)).expect_err(roles));
            assert!(refusal.contains(named), "{roles}: {refusal}");
        }
    }

    #[test]
    fn declaration_refuses_what_its_grammar_does_not_name() {
        for (body, named) in [
            ("", "missing field `repositories`"),
            (
                "[cluster.services]\nlog = { hosts = [\"a\"] }",
                "unknown field `services`",
            ),
        ] {
            let text = format!(
                "[cluster]\nnixpkgs = \"nixos-unstable\"\nstate-version = \"26.11\"\n{body}\n[nixos.hosts.a]\nlocation = \"metal\"\narchitecture = \"aarch64\"\n"
            );
            let refusal = chain(&parse(&text).expect_err(body));
            assert!(refusal.contains(named), "{body}: {refusal}");
        }
        let nested = with_roles("").replace(
            "architecture = \"aarch64\"",
            "architecture = \"aarch64\"\nfeatures = [\"shell/tmux\"]",
        );
        let refusal = chain(&parse(&nested).expect_err("a nested selection"));
        assert!(refusal.contains("a top-level selection name"), "{refusal}");
        let root = with_roles("").replace(
            "architecture = \"aarch64\"",
            "architecture = \"aarch64\"\nusers = [\"root\"]",
        );
        let refusal = chain(&parse(&root).expect_err("the superuser"));
        assert!(
            refusal.contains("other than `root`, found `root`"),
            "{refusal}"
        );
        let twice = with_roles("").replace(
            "architecture = \"aarch64\"",
            "architecture = \"aarch64\"\nfeatures = [\"shell\", \"shell\"]",
        );
        let refusal = chain(&parse(&twice).expect_err("a selection twice"));
        assert!(
            refusal.contains("expected each name once in features, found `shell` twice"),
            "{refusal}"
        );
        let branch = with_roles("").replace("nixos-unstable", "nixos unstable");
        let refusal = chain(&parse(&branch).expect_err("a branch with a space"));
        assert!(refusal.contains("nixpkgs branch name"), "{refusal}");
    }
}
