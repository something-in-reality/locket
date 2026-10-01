//! [`Manifest`]: `clusters/<name>/cluster.toml`, the declaration an operator writes, parsed and
//! held to the relations its grammar cannot state alone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use identity::Name;
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::host::Declared;
use crate::remote::{Remote, Repositories};
use crate::role::Role;
use crate::tree::{Root, RootName};

/// The file a cluster's declaration is written in.
pub(crate) const MANIFEST: &str = "cluster.toml";

/// The directory a data repository holds its clusters in.
pub(crate) const CLUSTERS: &str = "clusters";

/// The longest retention window a cluster may state, in days: ten years.
const GRACE_DAYS_MAX: u32 = 3650;

/// A cluster's declaration: `clusters/<name>/cluster.toml`, parsed.
///
/// It names the nixpkgs branch the hosts build from, the repositories the cluster depends on, the
/// roles and the hosts that hold them, and each NixOS host with its selections. [`Manifest::lock`]
/// resolves it into a [`Declaration`](crate::Declaration).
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
    pub(crate) roles: RolesTable,
    #[serde(default)]
    pub(crate) nixos: Nixos,
}

/// `[cluster]`: what holds for the whole cluster.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cluster {
    /// The nixpkgs branch the hosts build from, which the lock pins to a revision.
    pub(crate) nixpkgs: String,
}

/// `[roles]`: each role the cluster declares, with the hosts that hold it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RolesTable {
    pub(crate) log: Option<HostsTable>,
    pub(crate) object: Option<ObjectTable>,
    pub(crate) builder: Option<BuilderTable>,
}

/// `log = { hosts }`: a role's hosts.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostsTable {
    pub(crate) hosts: Vec<Name>,
}

/// `object = { hosts, grace-days }`: the replicas, and the days a superseded blob is kept.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ObjectTable {
    pub(crate) hosts: Vec<Name>,
    #[serde(rename = "grace-days")]
    pub(crate) grace_days: u32,
}

/// `builder = { hosts, jobs, cores }`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuilderTable {
    pub(crate) hosts: Vec<Name>,
    /// nix `--max-jobs`.
    #[serde(default = "default_jobs")]
    pub(crate) jobs: u32,
    /// nix `--cores`; 0 gives each job the whole machine.
    #[serde(default)]
    pub(crate) cores: u32,
}

/// The builder's default `--max-jobs`, which bounds rustc on the smallest host.
fn default_jobs() -> u32 {
    2
}

/// `[nixos]`: the NixOS hosts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Nixos {
    #[serde(default)]
    pub(crate) hosts: BTreeMap<Name, Declared>,
}

impl RolesTable {
    /// Returns the hosts a role is declared on, or `None` where the cluster does not declare it.
    pub(crate) fn hosts(&self, role: Role) -> Option<&[Name]> {
        match role {
            Role::Log => self.log.as_ref().map(|log| log.hosts.as_slice()),
            Role::Object => self.object.as_ref().map(|object| object.hosts.as_slice()),
            Role::Builder => self
                .builder
                .as_ref()
                .map(|builder| builder.hosts.as_slice()),
        }
    }

    /// Returns the roles `host` holds, in the grammar's order.
    pub(crate) fn held(&self, host: &Name) -> impl Iterator<Item = Role> + '_ {
        let host = host.clone();
        Role::ALL
            .into_iter()
            .filter(move |role| self.hosts(*role).is_some_and(|hosts| hosts.contains(&host)))
    }
}

impl Manifest {
    /// Reads the declaration of the cluster at `dir`, which is `<repository>/clusters/<name>`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the directory or `cluster.toml` fails to read, [`Error::Declared`] when
    /// the directory is no cluster's or the declaration's relations fail to hold, [`Error::Toml`]
    /// when the document breaks the grammar, and [`Error::Identity`] when the directory's name is
    /// no DNS label.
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
            .parse()?;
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

impl Document {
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
        if let Some(object) = &self.roles.object
            && !(1..=GRACE_DAYS_MAX).contains(&object.grace_days)
        {
            return Err(Error::declared(format!(
                "expected [roles] object `grace-days` from 1 to {GRACE_DAYS_MAX}, found {}",
                object.grace_days
            )));
        }
        for role in Role::ALL {
            let Some(hosts) = self.roles.hosts(role) else {
                continue;
            };
            if hosts.is_empty() {
                return Err(Error::declared(format!(
                    "expected at least one host for role `{role}`, found none"
                )));
            }
            if !role.replicated() && hosts.len() > 1 {
                return Err(Error::declared(format!(
                    "expected one host for role `{role}`, found {}",
                    hosts.len()
                )));
            }
            if let Some(twice) = first_duplicate(hosts.iter().map(Name::as_str)) {
                return Err(Error::declared(format!(
                    "expected each host once for role `{role}`, found `{twice}` twice"
                )));
            }
            if let Some(host) = hosts
                .iter()
                .find(|host| !self.nixos.hosts.contains_key(*host))
            {
                return Err(Error::declared(format!(
                    "role `{role}` names host `{host}`, which [nixos.hosts] does not declare"
                )));
            }
        }
        for (host, declared) in &self.nixos.hosts {
            for root in Root::ALL {
                if let Some(twice) = first_duplicate(declared.names(root).map(RootName::as_str)) {
                    return Err(Error::declared(format!(
                        "host `{host}`: expected each name once in {root}, found `{twice}` twice"
                    )));
                }
            }
        }
        Ok(())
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
            r#"log = { hosts = ["a"] }
               object = { hosts = ["a", "b"], grace-days = 30 }
               builder = { hosts = ["b"], jobs = 2, cores = 4 }"#,
        ))
        .expect("the declaration");
        let held: Vec<_> = document.roles.held(&"a".parse().expect("a name")).collect();
        assert_eq!(held, [Role::Log, Role::Object]);
        for (roles, named) in [
            (
                r#"log = { hosts = ["a", "b"] }"#,
                "expected one host for role `log`, found 2",
            ),
            (r"log = { hosts = [] }", "at least one host for role `log`"),
            (
                r#"object = { hosts = ["a", "a"], grace-days = 1 }"#,
                "`a` twice",
            ),
            (r#"builder = { hosts = ["ghost"] }"#, "names host `ghost`"),
            (
                r#"object = { hosts = ["a"], grace-days = 0 }"#,
                "`grace-days` from 1 to 3650, found 0",
            ),
            (r#"object = { hosts = ["a"] }"#, "grace-days"),
            (
                r#"provisioner = { hosts = ["a"] }"#,
                "unknown field `provisioner`",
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
                "[cluster]\nnixpkgs = \"nixos-unstable\"\n{body}\n[nixos.hosts.a]\nlocation = \"metal\"\narchitecture = \"aarch64\"\n"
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
            refusal.contains("expected a user name, found `root`"),
            "{refusal}"
        );
        let branch = with_roles("").replace("nixos-unstable", "nixos unstable");
        let refusal = chain(&parse(&branch).expect_err("a branch with a space"));
        assert!(refusal.contains("nixpkgs branch name"), "{refusal}");
    }
}
