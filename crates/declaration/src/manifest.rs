//! [`Manifest`], a locket's file parsed and validated, and where a locket's files are.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use identity::{Name, RelayUrl, file};
use nix::{FileSystemObject, FlakeRef, Platform};
use serde::de::{Error as _, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::error::{Error, Result};
use crate::host::{Class, Declared, Machine, StateVersion};
use crate::tree::{self, Import, Imports, ModuleName};

/// The file of a single locket, at the top of its directory.
pub const LOCKET: &str = "locket.toml";

/// The directory of a chain's lockets, at the top of its directory: a locket is
/// `chain/<name>.toml`. It is no locket's name.
pub const CHAIN: &str = "chain";

/// The extension of a locket's file, which its owner writes.
const MANIFEST: &str = "toml";

/// The extension of the file that locks a locket's flake inputs, which locket writes beside the
/// locket's file.
const LOCK: &str = "lock";

/// Returns the lockets of the directory `top`, by name: its `locket.toml`, named as it states, or
/// each `chain/<name>.toml`; none when `top` holds neither.
///
/// # Errors
///
/// [`Error::Io`] when `chain/` or `locket.toml` fails to read, [`Error::Toml`] when `locket.toml`
/// breaks the grammar, and [`Error::Declared`] when a locket's name is invalid.
pub fn lockets(top: &Path) -> Result<BTreeMap<Name, PathBuf>> {
    let listed = |path: &Path| -> Result<Vec<OsString>> {
        let entries = file::optional(fs_err::read_dir(top.join(path)))?;
        let names = entries
            .into_iter()
            .flatten()
            .map(|entry| Ok(entry?.file_name()));
        Ok(names.collect::<std::io::Result<_>>()?)
    };
    files(|path| top.join(path).is_file(), listed)?
        .into_iter()
        .map(|file| {
            let path = top.join(&file);
            let name = match stem(&file) {
                Some(_) => locate(&path, None)?.0,
                None => Manifest::read(&path)?.0,
            };
            Ok((name, path))
        })
        .collect()
}

/// Returns the locket files of a directory, relative to its top: `locket.toml` when `is_file`
/// says it is a file, and otherwise each `chain/<name>.toml` that is, of the entries `listed`
/// returns of `chain/`.
///
/// # Errors
///
/// The error of `listed`.
pub(crate) fn files(
    is_file: impl Fn(&Path) -> bool,
    listed: impl FnOnce(&Path) -> Result<Vec<OsString>>,
) -> Result<Vec<PathBuf>> {
    if is_file(Path::new(LOCKET)) {
        return Ok(vec![PathBuf::from(LOCKET)]);
    }
    let chain = Path::new(CHAIN);
    let files = listed(chain)?.into_iter().map(|name| chain.join(name));
    Ok(files
        .filter(|path| stem(path).is_some() && is_file(path))
        .collect())
}

/// Returns the file of locket `name` of a chain, `chain/<name>.toml`, relative to the top of its
/// directory.
#[must_use]
pub fn chained(name: &Name) -> PathBuf {
    Path::new(CHAIN).join(format!("{name}.{MANIFEST}"))
}

/// Returns the stem of `path` when it is a chain's locket file, `chain/<stem>.toml`.
fn stem(path: &Path) -> Option<&OsStr> {
    let chained = path.parent()?.file_name()? == CHAIN && path.extension()? == MANIFEST;
    chained.then(|| path.file_stem()).flatten()
}

/// Returns the path of the lock of the locket whose file is `file`: beside it, as `<stem>.lock`.
#[must_use]
pub fn lock(file: &Path) -> PathBuf {
    file.with_extension(LOCK)
}

/// Returns each host the locket file at `path`, `locket.toml` or `chain/<name>.toml`, declares.
/// Reads the one file, validated as [`Locket::open`](crate::Locket::open) validates it;
/// no import is walked and no secret opened.
///
/// # Errors
///
/// [`Error::Io`] when the file fails to read, [`Error::Declared`] when the path is no locket's or
/// the locket's relations fail to hold, and [`Error::Toml`] when the document breaks the
/// grammar.
pub fn hosts(path: impl AsRef<Path>) -> Result<BTreeMap<Name, Declared>> {
    Ok(Manifest::read(path.as_ref())?.1.hosts)
}

/// A locket's file, `locket.toml` or `chain/<name>.toml`, parsed and validated, with the
/// directory it sits in as [`directory`](crate::directory) reads it.
///
/// [`Manifest::resolve`] resolves it into a [`Locket`](crate::Locket).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Manifest {
    /// The locket's name.
    pub(crate) name: Name,
    /// The locket's file, relative to the top of its directory.
    pub(crate) file: PathBuf,
    /// The locket's file, parsed.
    pub(crate) document: Document,
    /// The locket's directory, less what its ignore files exclude.
    pub(crate) directory: FileSystemObject,
}

/// A locket's file as written: `[locket]`, `[roles]`, and `[hosts.<name>]` for each host, which
/// states all it takes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    pub(crate) locket: Locket,
    #[serde(deserialize_with = "roles")]
    pub(crate) roles: Roles,
    #[serde(default)]
    pub(crate) hosts: BTreeMap<Name, Declared>,
    /// `[defaults]`, refused with what states each of its keys.
    #[serde(default, deserialize_with = "refuse_defaults")]
    defaults: (),
}

/// `[roles]`, read: the roles the log's topology holds, and the gateway's hosts, which the locket's
/// file alone holds ([`crate::Role`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Roles {
    /// `store` and `builder`, as each `Declaration`'s topology holds them.
    pub(crate) topology: protocol::Roles,
    /// `gateway`'s hosts.
    pub(crate) gateway: Vec<Name>,
}

impl Roles {
    /// Returns each role of the locket's file with each host that holds it: the topology's, then
    /// `gateway`'s.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (crate::Role, &Name)> {
        let topology = self.topology.iter();
        let topology = topology.map(|(role, host)| (crate::Role::from(role), host));
        let gateway = self.gateway.iter().map(|host| (crate::Role::Gateway, host));
        topology.chain(gateway)
    }
}

/// `[roles]` as written: each role a list of hosts. `store` names the hosts of the object store,
/// the first of them holding the log.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenRoles {
    #[serde(deserialize_with = "role")]
    store: Vec<Name>,
    #[serde(default, deserialize_with = "role")]
    builder: Vec<Name>,
    #[serde(default, deserialize_with = "role")]
    gateway: Vec<Name>,
    /// `log`, refused, naming `store`.
    #[serde(default, rename = "log", deserialize_with = "refuse_split")]
    _log: (),
    /// `object`, refused, naming `store`.
    #[serde(default, rename = "object", deserialize_with = "refuse_split")]
    _object: (),
}

/// Refuses `log` and `object` of `[roles]`, naming `store`.
fn refuse_split<'de, D: Deserializer<'de>>(_: D) -> std::result::Result<(), D::Error> {
    Err(D::Error::custom(
        "unsupported role: `store = [\"<host>\", ...]` names the hosts of the object store, the \
         first of them holding the log",
    ))
}

/// Reads `[roles]`, the topology's through [`protocol::Roles::new`]: each `store` host holds the
/// object store and the first the log. A `store` naming no host, or a role naming one host twice,
/// is refused in the file's words.
fn roles<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Roles, D::Error> {
    let written = WrittenRoles::deserialize(deserializer)?;
    let twice = |role: crate::Role, found: &Name| {
        D::Error::custom(format!("duplicate host `{found}` in role `{role}`"))
    };
    let mut seen = BTreeSet::new();
    if let Some(found) = written.gateway.iter().find(|host| !seen.insert(*host)) {
        return Err(twice(crate::Role::Gateway, found));
    }
    let topology =
        protocol::Roles::new(written.store, written.builder).map_err(|error| match error {
            protocol::Error::Twice { role, found } => twice(crate::Role::from(role), &found),
            error => D::Error::custom(error),
        })?;
    Ok(Roles {
        topology,
        gateway: written.gateway,
    })
}

/// Reads a role's hosts, a list; a bare host is refused, naming the list form.
fn role<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Vec<Name>, D::Error> {
    struct Hosts;
    impl<'de> Visitor<'de> for Hosts {
        type Value = Vec<Name>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a list of hosts")
        }

        fn visit_str<E: serde::de::Error>(self, host: &str) -> std::result::Result<Self::Value, E> {
            Err(E::custom(format!(
                "unsupported host `{host}`: expected a list, `[\"{host}\"]`"
            )))
        }

        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut hosts = Vec::new();
            while let Some(host) = seq.next_element()? {
                hosts.push(host);
            }
            Ok(hosts)
        }
    }
    deserializer.deserialize_any(Hosts)
}

/// Refuses `[defaults]`, naming what states each of its keys.
fn refuse_defaults<'de, D: Deserializer<'de>>(_: D) -> std::result::Result<(), D::Error> {
    Err(D::Error::custom(
        "unsupported `[defaults]`: each host states its own `modules` and `users`, the locket \
         states `[locket] state-version`, and a cloud host's project is its `system`'s `project`",
    ))
}

/// `[locket] state-version`: the [`StateVersion`] of the locket's hosts of each class, the
/// release its first ones were installed with, as `{ nixos = "27.05", darwin = 6 }`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StateVersions {
    /// The NixOS hosts' release.
    pub(crate) nixos: Option<String>,
    /// The darwin hosts' number.
    pub(crate) darwin: Option<u32>,
}

impl StateVersions {
    /// Returns the state version of the hosts of `class`, if stated.
    pub(crate) fn of(&self, class: Class) -> Option<StateVersion> {
        match class {
            Class::Nixos => self.nixos.clone().map(StateVersion::Release),
            Class::Darwin => self.darwin.map(StateVersion::Number),
        }
    }
}

/// `[locket]`: what holds for the whole locket.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Locket {
    /// The locket's name: stated by `locket.toml`, and by a file of `chain/` as its stem.
    pub(crate) name: Option<Name>,
    /// The flake reference of the nixpkgs the hosts build from.
    pub(crate) nixpkgs: FlakeRef,
    /// The flake reference of the nix-darwin the darwin hosts compose with.
    pub(crate) nix_darwin: Option<FlakeRef>,
    /// The URL of the relay the locket's endpoints use, or n0's relays if absent.
    pub(crate) relay: Option<RelayUrl>,
    /// The state version of the hosts of each class.
    #[serde(default)]
    pub(crate) state_version: StateVersions,
    /// The modules whose parts' `locket` module states what the locket holds beside its hosts.
    #[serde(default)]
    pub(crate) modules: Vec<ModuleName>,
    /// The object storage that holds the locket's blobs, or none if absent: the store hosts'
    /// disks hold them.
    pub(crate) bucket: Option<Bucket>,
}

/// `[locket] bucket`, `{ project = "<project>" }`: the Cloud Storage bucket in the Google Cloud
/// project `project` that holds the locket's blobs, of which the disks of the store hosts
/// running in it are a cache.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bucket {
    /// The project, one a store host runs in.
    pub(crate) project: String,
}

impl Document {
    /// Returns the platform host `name` builds for, as [`Host::platform`](crate::Host::platform)
    /// states.
    ///
    /// # Panics
    ///
    /// Panics if the declaration holds no such host; [`Document::validate`] checks every role
    /// and hypervisor.
    pub(crate) fn platform(&self, name: &Name) -> Platform {
        match &self.hosts[name].machine {
            Machine::Own(platform) => *platform,
            Machine::Guest(guest) => self.platform(&guest.hypervisor).linux(),
            Machine::Cloud(cloud) => cloud.machine_type.platform(),
        }
    }

    /// Returns the machine that runs host `name`, a cloud host's in one of `projects`, the Google
    /// Cloud projects the accounts declare.
    ///
    /// # Panics
    ///
    /// Panics if the declaration holds no such host.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] for a cloud host whose project the accounts do not declare.
    pub(crate) fn machine(&self, name: &Name, projects: &BTreeMap<String, u64>) -> Result<Machine> {
        let machine = &self.hosts[name].machine;
        if let Machine::Cloud(cloud) = machine
            && !projects.contains_key(cloud.project())
        {
            return Err(crate::accounts::unknown_project(cloud.project(), name));
        }
        Ok(machine.clone())
    }

    /// Returns whether the host `name` is a Mac: a machine of its own on Darwin.
    fn mac(&self, name: &Name) -> bool {
        self.hosts.get(name).is_some_and(
            |declared| matches!(declared.machine, Machine::Own(platform) if platform.is_darwin()),
        )
    }

    /// Checks the relations the types cannot state.
    fn validate(&self) -> Result<()> {
        if let Some((role, host)) = self
            .roles
            .iter()
            .find(|(_, host)| !self.hosts.contains_key(*host))
        {
            return Err(Error::declared(format!(
                "unknown host `{host}` in role `{role}`"
            )));
        }
        for (host, declared) in &self.hosts {
            if let Machine::Guest(guest) = &declared.machine
                && !self.mac(&guest.hypervisor)
            {
                return Err(Error::declared(format!(
                    "invalid hypervisor `{}` of host `{host}`: not a declared Mac",
                    guest.hypervisor
                )));
            }
        }
        if let Some(bucket) = &self.locket.bucket {
            let project = bucket.project.as_str();
            let runs_in = |host: &Name| matches!(&self.hosts[host].machine, Machine::Cloud(cloud) if cloud.project() == project);
            if !self.roles.topology.store().any(runs_in) {
                return Err(Error::declared_with_help(
                    format!("invalid bucket project `{project}`: no store host runs in it"),
                    "a store host reaches its bucket as its instance's service account, so the \
                     bucket is in a store host's project",
                ));
            }
        }
        if let [_, second, ..] = self.roles.gateway.as_slice() {
            let role = crate::Role::Gateway;
            return Err(Error::declared_with_help(
                format!("second host `{second}` in role `{role}`"),
                format!("`{role}` {}", role.definition()),
            ));
        }
        let admits = |(role, host): &(crate::Role, &Name)| {
            let machine = &self.hosts[*host].machine;
            role.admits(Class::from(self.platform(host)), machine)
        };
        if let Some((role, host)) = self.roles.iter().find(|held| !admits(held)) {
            return Err(Error::declared_with_help(
                format!("role `{role}` not permitted on host `{host}`"),
                format!("`{role}` {}", role.definition()),
            ));
        }
        let darwin = self
            .hosts
            .iter()
            .find(|(name, _)| Class::from(self.platform(name)) == Class::Darwin);
        if let (None, Some((host, _))) = (&self.locket.nix_darwin, darwin) {
            return Err(Error::declared(format!(
                "missing `nix-darwin` in `[locket]` for Mac `{host}`"
            )));
        }
        let classes: BTreeSet<Class> = self
            .hosts
            .keys()
            .map(|name| Class::from(self.platform(name)))
            .collect();
        if let Some(class) = [Class::Nixos, Class::Darwin].into_iter().find(|class| {
            self.locket.state_version.of(*class).is_some() && !classes.contains(class)
        }) {
            let class = class.as_str();
            return Err(Error::declared_with_help(
                format!("unused `{class}` in `[locket] state-version`"),
                format!("the locket has no {class} host"),
            ));
        }
        let mut seen = BTreeSet::new();
        if let Some(twice) = self.locket.modules.iter().find(|name| !seen.insert(*name)) {
            return Err(Error::declared(format!(
                "duplicate `{}` in `[locket] modules`",
                twice.as_str()
            )));
        }
        for (host, declared) in &self.hosts {
            let modules = declared
                .modules
                .iter()
                .map(|name| ("modules", name.as_str()));
            let users = declared.users.iter().map(|user| ("users", user.as_str()));
            let apps = declared.apps.iter().map(|app| ("apps", app.as_str()));
            let mut seen = BTreeSet::new();
            let mut named = modules.chain(users).chain(apps);
            if let Some((key, twice)) = named.find(|named| !seen.insert(*named)) {
                return Err(Error::declared(format!(
                    "duplicate `{twice}` in `{key}` of host `{host}`"
                )));
            }
        }
        Ok(())
    }

    /// Parses `text`, the locket's file read at `path`, and checks its relations.
    pub(crate) fn parse(text: &str, path: &Path) -> Result<Self> {
        let document: Document = toml::from_str(text).map_err(|source| Error::Toml {
            path: path.to_owned(),
            source,
        })?;
        document.validate()?;
        Ok(document)
    }
}

/// Returns the locket's name and the top of its directory from `path`, `<top>/locket.toml`, whose
/// `[locket] name` is `stated`, or `<top>/chain/<name>.toml`, which states no other name. No
/// locket is named [`CHAIN`].
fn locate(path: &Path, stated: Option<&Name>) -> Result<(Name, PathBuf)> {
    let invalid =
        |why: String| Error::declared(format!("invalid locket file `{}`: {why}", path.display()));
    let (name, top) = if path.file_name().is_some_and(|name| name == LOCKET) {
        let name = stated.ok_or_else(|| invalid(String::from("missing `name` in `[locket]`")))?;
        (name.clone(), path.parent())
    } else if let Some(stem) = stem(path) {
        let name: Name = (stem.to_str().unwrap_or_default().parse())
            .map_err(|error| invalid(format!("{error}")))?;
        if let Some(stated) = stated.filter(|stated| **stated != name) {
            return Err(invalid(format!(
                "mismatched name `{stated}`: a locket of `{CHAIN}/` is named by its file"
            )));
        }
        (name, path.parent().and_then(Path::parent))
    } else {
        return Err(invalid(format!(
            "expected `{LOCKET}` or `{CHAIN}/<NAME>.{MANIFEST}`"
        )));
    };
    if name.as_str() == CHAIN {
        return Err(invalid(format!("reserved name `{CHAIN}`")));
    }
    let top = top.ok_or_else(|| invalid(String::from("no parent directory")))?;
    Ok((name, top.to_owned()))
}

impl Manifest {
    /// Reads the locket file at `path`, `locket.toml` or `chain/<name>.toml`, without its
    /// directory, and returns the locket's name and parsed file.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, [`Error::Toml`] if it breaks the grammar, and
    /// [`Error::Declared`] if the path or the name is not a locket's or a relation fails.
    pub(crate) fn read(path: &Path) -> Result<(Name, Document)> {
        let document = Document::parse(&fs_err::read_to_string(path)?, path)?;
        let (name, _) = locate(path, document.locket.name.as_ref())?;
        Ok((name, document))
    }

    /// Reads the locket at `path`, `locket.toml` or `chain/<name>.toml`, and its directory.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] or [`Error::Ignore`] if the directory or file cannot be read,
    /// [`Error::Toml`] if the file breaks the grammar, and [`Error::Declared`] if the locket does
    /// not resolve.
    pub(crate) fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = fs_err::canonicalize(path.as_ref())?;
        let document = Document::parse(&fs_err::read_to_string(&path)?, &path)?;
        let (name, top) = locate(&path, document.locket.name.as_ref())?;
        let file = path
            .strip_prefix(&top)
            .expect("a locket's file is below the top of its directory")
            .to_owned();
        Ok(Manifest {
            directory: tree::directory(&top)?,
            name,
            file,
            document,
        })
    }

    /// Walks every directory the manifest's hosts and `[locket] modules` import, once.
    pub(crate) fn walk(&self) -> Result<Imports> {
        let mut imports = Imports::default();
        imports.walk(&self.directory, self.modules())?;
        for (host, declared) in &self.document.hosts {
            imports
                .walk(&self.directory, declared.imports())
                .map_err(|source| Error::Host {
                    host: host.clone(),
                    source: Box::new(source),
                })?;
        }
        Ok(imports)
    }

    /// Returns the imports of `[locket] modules`.
    pub(crate) fn modules(&self) -> impl Iterator<Item = Import<'_>> {
        self.document.locket.modules.iter().map(Import::Module)
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use protocol::Role;

    use super::*;
    use crate::error::render;
    use crate::host::Description;

    fn parse(text: &str) -> Result<Document> {
        Document::parse(text, Path::new("chain/dev.toml"))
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
            [locket]
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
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
            r#"store = ["a", "b"]
               builder = ["b"]"#,
        ))
        .expect("the declaration");
        let held = |host| {
            document
                .roles
                .topology
                .held(&name(host))
                .collect::<Vec<_>>()
        };
        assert_eq!(held("a"), [Role::Log, Role::Object]);
        assert_eq!(held("b"), [Role::Object, Role::Builder]);
        for (roles, named) in [
            ("store = []", "missing host of role `store`"),
            (
                "store = \"a\"",
                "unsupported host `a`: expected a list, `[\"a\"]`",
            ),
            (
                "store = [\"a\"]\nbuilder = \"b\"",
                "unsupported host `b`: expected a list, `[\"b\"]`",
            ),
            (
                "store = [\"a\", \"b\", \"a\"]",
                "duplicate host `a` in role `store`",
            ),
            (
                "store = [\"a\"]\nlog = [\"a\"]",
                "unsupported role: `store = [\"<host>\", ...]` names the hosts of the object store",
            ),
            (
                "store = [\"a\"]\nobject = [\"a\"]",
                "unsupported role: `store = [\"<host>\", ...]` names the hosts of the object store",
            ),
            (r#"builder = ["a"]"#, "missing field `store`"),
            (
                "store = [\"a\"]\nbuilder = [\"b\", \"b\"]",
                "duplicate host `b` in role `builder`",
            ),
            (
                "store = [\"a\"]\nbuilder = [\"ghost\"]",
                "unknown host `ghost` in role `builder`",
            ),
            (
                "store = [\"ghost\"]",
                "unknown host `ghost` in role `store`",
            ),
            ("store = [\"a\"]\nrelay = [\"a\"]", "unknown field `relay`"),
        ] {
            let refusal = chain(&parse(&with(roles)).expect_err(roles));
            assert!(refusal.contains(named), "{roles}: {refusal}");
        }
    }

    // `with` and a darwin host `laptop` on aarch64, with the nix-darwin that composes it.
    fn with_darwin(roles: &str) -> String {
        with(roles).replacen(
            "[roles]",
            "nix-darwin = \"github:nix-darwin/nix-darwin\"\n            [roles]",
            1,
        ) + "[hosts.laptop]\nsystem = \"aarch64-darwin\"\n"
    }

    // A darwin host holds the log and a blob store but builds for no other host, and its system
    // decides its class.
    #[test]
    fn darwin_host_holds_no_builder() {
        let document =
            parse(&with_darwin("store = [\"a\"]\nbuilder = [\"a\"]")).expect("the declaration");
        assert_eq!(document.platform(&name("laptop")), Platform::Aarch64Darwin);
        let roles = "store = [\"laptop\"]\nbuilder = [\"a\"]";
        let document = parse(&with_darwin(roles)).expect("the log and an object host on a Mac");
        let held = document
            .roles
            .topology
            .held(&name("laptop"))
            .collect::<Vec<_>>();
        assert_eq!(held, [Role::Log, Role::Object]);
        let roles = "store = [\"a\"]\nbuilder = [\"a\", \"laptop\"]";
        let refusal = parse(&with_darwin(roles)).expect_err(roles);
        let mut rendered = format!("{refusal}\n");
        let refusal = parse(&with_darwin("store = [\"a\"]").replacen(
            "nix-darwin = \"github:nix-darwin/nix-darwin\"\n",
            "",
            1,
        ))
        .expect_err("no nix-darwin");
        rendered.push_str(&render(&refusal));
        expect![[r#"
            role `builder` not permitted on host `laptop`
            missing `nix-darwin` in `[locket]` for Mac `laptop`"#]]
        .assert_eq(&rendered);
    }

    // A guest's `system` is a table of its hypervisor, memory, disk and shares: it runs its darwin
    // hypervisor's architecture on Linux.
    #[test]
    fn guest_takes_its_hypervisors_architecture_on_linux() {
        let guest = |system: &str| {
            with_darwin("store = [\"a\"]") + &format!("[hosts.dev]\nsystem = {{ {system} }}\n")
        };
        let document = parse(&guest(
            "hypervisor = \"laptop\", memory = \"12GiB\", disk = \"64GiB\", \
             shares = [\"code\", \"notes/work\"]",
        ))
        .expect("a guest of the darwin host");
        assert_eq!(document.platform(&name("dev")), Platform::Aarch64Linux);
        let Machine::Guest(declared) = &document.hosts[&name("dev")].machine else {
            panic!("a guest");
        };
        assert_eq!(declared.hypervisor, name("laptop"));
        assert_eq!(declared.memory.as_u64(), 12 << 30);
        assert_eq!(declared.disk.as_u64(), 64 << 30);
        let shares: Vec<_> = declared.shares.iter().map(|share| share.as_str()).collect();
        assert_eq!(shares, ["code", "notes/work"]);
        let unshared = parse(&guest(
            "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\"",
        ))
        .expect("a guest sharing nothing");
        assert!(
            matches!(&unshared.hosts[&name("dev")].machine, Machine::Guest(guest) if guest.shares.is_empty() && !guest.nested_virtualization)
        );
        let nested = parse(&guest(
            "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\", \
             nested-virtualization = true",
        ))
        .expect("a guest with nested virtualization");
        assert!(
            matches!(&nested.hosts[&name("dev")].machine, Machine::Guest(guest) if guest.nested_virtualization)
        );
        for (system, named) in [
            (
                "hypervisor = \"laptop\", disk = \"64GiB\"",
                "missing field `memory`",
            ),
            (
                "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\", zone = \"us-central1-a\"",
                "unknown field `zone`",
            ),
            (
                "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\", shares = [\"../etc\"]",
                "expected a relative path, without `.` or `..` components",
            ),
            (
                "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\", shares = [\"/etc\"]",
                "expected a relative path, without `.` or `..` components",
            ),
            (
                "hypervisor = \"dev\", memory = \"1GiB\", disk = \"1GiB\"",
                "invalid hypervisor `dev` of host",
            ),
            (
                "hypervisor = \"ghost\", memory = \"1GiB\", disk = \"1GiB\"",
                "invalid hypervisor `ghost` of host",
            ),
            (
                "hypervisor = \"a\", memory = \"1GiB\", disk = \"1GiB\"",
                "invalid hypervisor `a` of host",
            ),
        ] {
            let refusal = chain(&parse(&guest(system)).expect_err(system));
            assert!(refusal.contains(named), "{system}: {refusal}");
        }
    }

    // A host's `system` is a platform, a guest's table or a cloud host's table, and the host's
    // table holds none of their keys.
    #[test]
    fn system_is_a_platform_or_a_table_of_hypervisor_or_zone() {
        let host = |keys: &str| with_darwin("store = [\"a\"]") + &format!("[hosts.dev]\n{keys}\n");
        for (keys, named) in [
            ("users = []", "missing field `system`"),
            (
                "system = { memory = \"1GiB\", disk = \"1GiB\" }",
                "expected a platform such as `aarch64-linux`, a guest's table with \
                 `hypervisor`, or a cloud host's table with `zone`",
            ),
            ("system = 64", "expected a platform such as `aarch64-linux`"),
            (
                "system = \"aarch64-linux\"\nmemory = \"1GiB\"",
                "unknown field `memory`",
            ),
            (
                "system = \"aarch64-linux\"\nhypervisor = \"laptop\"",
                "unknown field `hypervisor`",
            ),
        ] {
            let refusal = chain(&parse(&host(keys)).expect_err(keys));
            assert!(refusal.contains(named), "{keys}: {refusal}");
        }
    }

    // A host states all its modules and users, each once; `[defaults]` is refused, naming what
    // takes its place.
    #[test]
    fn a_host_states_its_own_modules_and_users() {
        let text = with("store = [\"a\"]").replacen(
            "[hosts.b]",
            "[hosts.b]\nmodules = [\"base\", \"shell\"]\nusers = [\"dyl\", \"sam\"]",
            1,
        );
        let document = parse(&text).expect("the declaration");
        let host = &document.hosts[&name("b")];
        let modules: Vec<_> = host.modules.iter().map(|module| module.as_str()).collect();
        assert_eq!(modules, ["base", "shell"]);
        let users: Vec<_> = host.users.iter().map(|user| user.as_str()).collect();
        assert_eq!(users, ["dyl", "sam"]);
        assert!(document.hosts[&name("a")].users.is_empty());

        let twice = text.replacen("\"shell\"", "\"base\"", 1);
        let refusal = parse(&twice).expect_err("a module twice");
        expect!["duplicate `base` in `modules` of host `b`"].assert_eq(&render(&refusal));
        for defaults in [
            "modules = [\"base\"]",
            "users = [\"dyl\"]",
            "state-version = { nixos = \"26.11\" }",
            "project = \"acme-infra\"",
        ] {
            let text = text.replacen("[roles]", &format!("[defaults]\n{defaults}\n[roles]"), 1);
            let refusal = chain(&parse(&text).expect_err(defaults));
            assert!(
                refusal.contains(
                    "unsupported `[defaults]`: each host states its own `modules` and `users`, \
                     the locket states `[locket] state-version`"
                ),
                "{defaults}: {refusal}"
            );
        }
    }

    // A cloud host's `system` is a table of its project, zone, machine type and disk, and it
    // builds for its machine type's architecture on Linux. A host states no ports: its
    // firewall's are its system's.
    #[test]
    fn cloud_host_states_its_instance_as_its_system() {
        let host =
            |keys: &str| with_darwin("store = [\"a\"]") + &format!("[hosts.forge]\n{keys}\n");
        let instance = "system = { project = \"acme-infra\", zone = \"us-central1-a\", \
                        machine-type = \"c4a-standard-4\", disk = \"100GiB\" }";
        let document = parse(&host(instance)).expect("a cloud host");
        let machine = document.machine(
            &name("forge"),
            &BTreeMap::from([("acme-infra".to_owned(), 1)]),
        );
        let Machine::Cloud(cloud) = machine.expect("a machine") else {
            panic!("an instance");
        };
        assert_eq!(cloud.project(), "acme-infra");
        assert_eq!(cloud.zone().to_string(), "us-central1-a");
        assert_eq!(cloud.machine_type(), "c4a-standard-4");
        assert_eq!(cloud.disk(), 100);
        assert_eq!((cloud.snapshots(), cloud.restore()), (None, None));
        let snapshotted = instance.replace(
            " }",
            ", snapshots = { every = \"4h\", keep = \"14d\" }, restore = \"dev-forge-1\" }",
        );
        let document = parse(&host(&snapshotted)).expect("a snapshotted host");
        let machine = document.machine(
            &name("forge"),
            &BTreeMap::from([("acme-infra".to_owned(), 1)]),
        );
        let Machine::Cloud(cloud) = machine.expect("a machine") else {
            panic!("an instance");
        };
        let schedule = cloud.snapshots().expect("a schedule");
        assert_eq!((schedule.hours, schedule.days), (4, 14));
        assert_eq!(
            cloud.restore().map(ToString::to_string).as_deref(),
            Some("dev-forge-1")
        );
        assert_eq!(document.platform(&name("forge")), Platform::Aarch64Linux);
        for (machine_type, platform) in [
            ("n4a-standard-2", Platform::Aarch64Linux),
            ("t2a-standard-1", Platform::Aarch64Linux),
            ("e2-medium", Platform::X86_64Linux),
            ("c4-standard-4", Platform::X86_64Linux),
        ] {
            let document = parse(&host(&instance.replace("c4a-standard-4", machine_type)))
                .expect(machine_type);
            assert_eq!(
                document.platform(&name("forge")),
                platform,
                "{machine_type}"
            );
        }
        let guest = parse(&host(
            "system = { hypervisor = \"laptop\", memory = \"1GiB\", disk = \"8GiB\" }",
        ))
        .expect("a guest");
        assert!(matches!(
            guest.hosts[&name("forge")].machine,
            Machine::Guest(_)
        ));
        for (keys, named) in [
            (
                String::from("system = { project = \"acme-infra\", zone = \"us-central1-a\" }"),
                "missing field `machine-type`",
            ),
            (
                instance.replace("project = \"acme-infra\", ", ""),
                "missing field `project`",
            ),
            (
                instance.replace(" }", ", memory = \"1GiB\" }"),
                "unknown field `memory`",
            ),
            (
                instance.replace("project", "hypervisor = \"laptop\", project"),
                "unknown field `machine-type`, expected one of `hypervisor`",
            ),
            (instance.replace("100GiB", "100GB"), "a whole number of GiB"),
            (
                instance.replace("us-central1-a", "us-central1"),
                "invalid zone `us-central1`",
            ),
            (instance.replace("c4a-standard-4", "C4A"), "a machine type"),
            (
                instance.replace(" }", ", snapshots = { every = \"5h\", keep = \"14d\" } }"),
                "invalid snapshot interval `5h`",
            ),
            (
                instance.replace(" }", ", snapshots = { every = \"4h\" } }"),
                "missing field `keep`",
            ),
            (
                instance.replace(" }", ", restore = \"Snapshot\" }"),
                "invalid snapshot `Snapshot`",
            ),
            (
                format!("{instance}\nports = [\"443/tcp\"]"),
                "unknown field `ports`",
            ),
        ] {
            let refusal = chain(&parse(&host(&keys)).expect_err(&keys));
            assert!(refusal.contains(named), "{keys}: {refusal}");
        }
    }

    // A host's `description` is optional, one trimmed non-empty line, and a machine says its kind.
    #[test]
    fn host_may_carry_a_description() {
        let with_description = |value: &str| {
            let host = format!("[hosts.b]\ndescription = {value}");
            with("store = [\"a\"]").replacen("[hosts.b]", &host, 1)
        };
        let document = parse(&with_description("\"  builds the others \"")).expect("a host");
        let described = |host: &str| document.hosts[&name(host)].description.clone();
        assert_eq!(described("a"), None);
        assert_eq!(
            described("b"),
            Some(Description::try_from(String::from("builds the others")).expect("a line"))
        );
        for value in ["\"\"", "\" \"", "\"one\\ntwo\"", "1"] {
            assert!(parse(&with_description(value)).is_err(), "{value}");
        }
        let text = with_darwin("store = [\"a\"]")
            + "[hosts.guest]\nsystem = { hypervisor = \"laptop\", memory = \"1GiB\", disk = \"8GiB\" }\n\
               [hosts.forge]\nsystem = { project = \"p\", zone = \"us-central1-a\", \
               machine-type = \"c4a-standard-4\", disk = \"100GiB\" }\n";
        let document = parse(&text).expect("the declaration");
        let kind = |host: &str| document.hosts[&name(host)].machine.to_string();
        let kinds = ["laptop", "a", "guest", "forge"].map(kind);
        assert_eq!(kinds, ["macOS", "aarch64-linux", "laptop", "GCP"]);
    }

    // `[locket] bucket` names the project of a store host; a project no store host runs in is
    // refused, naming why, and a locket that states none has none.
    #[test]
    fn the_bucket_is_in_a_store_hosts_project() {
        let cloud = |project: &str| {
            format!(
                "system = {{ project = \"{project}\", zone = \"us-central1-a\", \
                 machine-type = \"c4a-standard-4\", disk = \"100GiB\" }}\n"
            )
        };
        let text = |bucket: &str| {
            with("store = [\"a\", \"vault\"]").replacen(
                "[locket]\n",
                &format!("[locket]\n{bucket}"),
                1,
            ) + "[hosts.vault]\n"
                + &cloud("acme-infra")
                + "[hosts.edge]\n"
                + &cloud("acme-edge")
        };
        let none = parse(&text("")).expect("no bucket");
        assert_eq!(none.locket.bucket, None);
        let stated = parse(&text("bucket = { project = \"acme-infra\" }\n")).expect("a bucket");
        let project = stated.locket.bucket.map(|bucket| bucket.project);
        assert_eq!(project.as_deref(), Some("acme-infra"));
        let refusals = ["acme-edge", "acme-other"].map(|project| {
            let refusal = parse(&text(&format!("bucket = {{ project = \"{project}\" }}\n")))
                .expect_err(project);
            assert!(matches!(refusal, Error::Declared { .. }), "{refusal:?}");
            render(&refusal)
        });
        expect![[r#"
            invalid bucket project `acme-edge`: no store host runs in it
              help: a store host reaches its bucket as its instance's service account, so the bucket is in a store host's project
            invalid bucket project `acme-other`: no store host runs in it
              help: a store host reaches its bucket as its instance's service account, so the bucket is in a store host's project"#]]
        .assert_eq(&refusals.join("\n"));
        let unknown = parse(&text("bucket = { name = \"b\" }\n")).expect_err("a name");
        assert!(matches!(unknown, Error::Toml { .. }), "{unknown:?}");
    }

    // A cloud host's project is one the accounts declare; another is refused, naming the file
    // that declares it.
    #[test]
    fn a_cloud_host_names_a_declared_project() {
        let text = with("store = [\"a\"]")
            + "[hosts.forge]\nsystem = { project = \"acme-infra\", zone = \"us-central1-a\", \
               machine-type = \"c4a-standard-4\", disk = \"100GiB\" }\n";
        let document = parse(&text).expect("the declaration");
        let projects = |projects: &[&str]| projects.iter().map(|&p| (p.to_owned(), 1)).collect();
        let machine = document.machine(&name("forge"), &projects(&["acme-infra", "other"]));
        assert!(matches!(machine, Ok(Machine::Cloud(cloud)) if cloud.project() == "acme-infra"));
        let refusal = document
            .machine(&name("forge"), &projects(&["other"]))
            .expect_err("an undeclared project");
        expect![[r#"
            unknown project `acme-infra` of host `forge`
              help: declare it as `accounts/google-cloud/acme-infra.toml`"#]]
        .assert_eq(&render(&refusal));
    }

    // A host's name may begin with a digit, as a table's key and as a role's host.
    #[test]
    fn host_name_may_begin_with_a_digit() {
        let text = with("store = [\"012\"]").replacen("[hosts.a]", "[hosts.012]", 1);
        let document = parse(&text).expect("the declaration");
        assert_eq!(*document.roles.topology.log(), name("012"));
        assert_eq!(document.platform(&name("012")), Platform::Aarch64Linux);
    }

    #[test]
    fn declaration_refuses_what_its_grammar_does_not_name() {
        let base = with("store = [\"a\"]");
        for (from, to, named) in [
            (
                "[roles]",
                "repositories = 1\n[roles]",
                "unknown field `repositories`",
            ),
            (
                "[roles]",
                "state-version = { freebsd = 1 }\n[roles]",
                "unknown field `freebsd`",
            ),
            (
                "[roles]",
                "state-version = { darwin = 6 }\n[roles]",
                "unused `darwin` in `[locket] state-version`",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nmodules = [\"apps/alt\"]",
                "a module's name, a directory of modules/",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nusers = [\"root\"]",
                "other than `root`",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nmodules = [\"shell\", \"shell\"]",
                "duplicate `shell` in `modules` of host",
            ),
            (
                "system = \"aarch64-linux\"",
                "system = \"aarch64-linux\"\nusers = [\"dyl\", \"dyl\"]",
                "duplicate `dyl` in `users` of host",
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
                "[roles]",
                "relay = \"relay.example.org\"\n[roles]",
                "relative URL without a base",
            ),
        ] {
            let text = base.replacen(from, to, 1);
            let refusal = chain(&parse(&text).expect_err(to));
            assert!(refusal.contains(named), "{to}: {refusal}");
        }
    }

    // `[locket] relay` is a URL, and a declaration without the key declares no relay.
    #[test]
    fn relay_is_an_optional_url() {
        let base = with("store = [\"a\"]");
        assert_eq!(parse(&base).expect("the declaration").locket.relay, None);
        let text = base.replacen(
            "[roles]",
            "relay = \"https://relay.example.org\"\n[roles]",
            1,
        );
        let relay = parse(&text).expect("the declaration").locket.relay;
        let relay = relay.as_ref().map(|relay| relay.as_str());
        assert_eq!(relay, Some("https://relay.example.org/"));
    }
}
