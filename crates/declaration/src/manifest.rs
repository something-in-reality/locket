//! [`Manifest`], a locket's file parsed and validated, and where a locket's files are.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use identity::{Name, RelayUrl};
use nix::{FileSystemObject, FlakeRef, Platform};
use protocol::Roles;
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::host::{Class, Declared, Machine, StateVersion};
use crate::tree::{self, Imports, ModuleName};
use identity::UserName;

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
    let single = top.join(LOCKET);
    if single.is_file() {
        let (name, _) = Manifest::read(&single)?;
        return Ok(BTreeMap::from([(name, single)]));
    }
    let entries = match fs_err::read_dir(top.join(CHAIN)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        entries => entries?,
    };
    let mut lockets = BTreeMap::new();
    for entry in entries {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|e| e == MANIFEST) {
            let (name, _) = locate(&path, None)?;
            lockets.insert(name, path);
        }
    }
    Ok(lockets)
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

/// A locket's file as written: `[locket]`, `[roles]`, `[defaults]`, and `[hosts.<name>]` for
/// each host.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    pub(crate) locket: Locket,
    pub(crate) roles: Roles,
    /// What every host takes, ahead of what it lists.
    #[serde(default)]
    pub(crate) defaults: Defaults,
    #[serde(default)]
    pub(crate) hosts: BTreeMap<Name, Declared>,
}

/// `[defaults]`: the modules and users every host takes ahead of its own, each class's state
/// version, and the project of every cloud host that states none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Defaults {
    #[serde(default)]
    pub(crate) modules: Vec<ModuleName>,
    #[serde(default)]
    pub(crate) users: Vec<UserName>,
    /// The state version of a host that states none, by class.
    #[serde(default)]
    pub(crate) state_version: StateVersions,
    /// The Google Cloud project of every cloud host that states none of its own.
    pub(crate) project: Option<String>,
}

/// `[defaults] state-version`: the [`StateVersion`] a host of each class takes if it states none,
/// as `{ nixos = "27.05", darwin = 6 }`.
///
/// A host's state version should not change after it is installed; changing a default changes it
/// for every host of the class that does not state its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StateVersions {
    /// A NixOS host's release.
    pub(crate) nixos: Option<String>,
    /// A darwin host's number.
    pub(crate) darwin: Option<u32>,
}

impl StateVersions {
    /// Returns the state version a host of `class` takes if it states none.
    fn of(&self, class: Class) -> Option<StateVersion> {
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

    /// Returns the machine that runs host `name`, a cloud host's project its own or
    /// `[defaults] project`.
    ///
    /// # Panics
    ///
    /// Panics if the declaration holds no such host.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] for a cloud host that states no project when `[defaults]` states none.
    pub(crate) fn machine(&self, name: &Name) -> Result<Machine> {
        let project = self.defaults.project.as_deref();
        let machine = self.hosts[name].machine.clone().placed(project);
        machine.ok_or_else(|| {
            Error::declared(format!(
                "missing `project` of cloud host `{name}`: state it in its `system`, or for \
                 every cloud host as `[defaults] project`"
            ))
        })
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
            self.machine(host)?;
            if let Machine::Guest(guest) = &declared.machine
                && !self.mac(&guest.hypervisor)
            {
                return Err(Error::declared(format!(
                    "invalid hypervisor `{}` of host `{host}`: not a declared Mac",
                    guest.hypervisor
                )));
            }
        }
        // A Mac builds its own system alone, so it builds for no other host.
        if let Some(host) = self
            .roles
            .builder()
            .iter()
            .find(|host| Class::from(self.platform(host)) == Class::Darwin)
        {
            return Err(Error::declared(format!(
                "role `builder` not permitted on Mac `{host}`"
            )));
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
        for (host, declared) in &self.hosts {
            let modules = declared
                .modules
                .iter()
                .map(|name| ("modules", name.as_str()));
            let users = declared.users.iter().map(|user| ("users", user.as_str()));
            let mut seen = BTreeSet::new();
            if let Some((key, twice)) = modules.chain(users).find(|named| !seen.insert(*named)) {
                return Err(Error::declared(format!(
                    "duplicate `{twice}` in `{key}` of host `{host}`, with `[defaults]`'s"
                )));
            }
        }
        Ok(())
    }

    /// Parses `text`, the locket's file read at `path`, applies `[defaults]` to each host, and
    /// checks its relations.
    fn parse(text: &str, path: &Path) -> Result<Self> {
        let mut document: Document = toml::from_str(text).map_err(|source| Error::Toml {
            path: path.to_owned(),
            source,
        })?;
        for declared in document.hosts.values_mut() {
            let mut modules = document.defaults.modules.clone();
            modules.append(&mut declared.modules);
            declared.modules = modules;
            let mut users = document.defaults.users.clone();
            users.append(&mut declared.users);
            declared.users = users;
        }
        document.validate()?;
        let classes: Vec<_> = document
            .hosts
            .keys()
            .map(|name| (name.clone(), Class::from(document.platform(name))))
            .collect();
        for (name, class) in classes {
            let declared = document
                .hosts
                .get_mut(&name)
                .expect("a host of the document");
            if declared.state_version.is_none() {
                declared.state_version = document.defaults.state_version.of(class);
            }
        }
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
    } else if path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == CHAIN)
        && path
            .extension()
            .is_some_and(|extension| extension == MANIFEST)
    {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default();
        let name: Name = stem.parse().map_err(|error| invalid(format!("{error}")))?;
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

    /// Walks every directory the manifest's hosts import, once.
    pub(crate) fn walk(&self) -> Result<Imports> {
        let mut imports = Imports::default();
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
}

#[cfg(test)]
mod tests {
    use protocol::Role;

    use super::*;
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
                "duplicate host `b` in role `builder`",
            ),
            (
                "log = \"a\"\nbuilder = [\"ghost\"]",
                "unknown host `ghost` in role `builder`",
            ),
            ("log = \"ghost\"", "unknown host `ghost` in role `log`"),
            ("log = \"a\"\nstore = [\"a\"]", "unknown field `store`"),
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
            parse(&with_darwin("log = \"a\"\nbuilder = [\"a\"]")).expect("the declaration");
        assert_eq!(document.platform(&name("laptop")), Platform::Aarch64Darwin);
        let roles = "log = \"laptop\"\nobject = [\"laptop\"]\nbuilder = [\"a\"]";
        let document = parse(&with_darwin(roles)).expect("the log and an object host on a Mac");
        let held = document.roles.held(&name("laptop")).collect::<Vec<_>>();
        assert_eq!(held, [Role::Log, Role::Object]);
        let roles = "log = \"a\"\nbuilder = [\"a\", \"laptop\"]";
        let refusal = chain(&parse(&with_darwin(roles)).expect_err(roles));
        assert!(
            refusal.contains("role `builder` not permitted on Mac `laptop`"),
            "{refusal}"
        );
        let refusal = chain(
            &parse(&with_darwin("log = \"a\"").replacen(
                "nix-darwin = \"github:nix-darwin/nix-darwin\"\n",
                "",
                1,
            ))
            .expect_err("no nix-darwin"),
        );
        assert!(
            refusal.contains("missing `nix-darwin` in `[locket]`") && refusal.contains("`laptop`"),
            "{refusal}"
        );
    }

    // A guest's `system` is a table of its hypervisor, memory, disk, shares and displays, which
    // the hypervisor reads as a `u32`, 0 headless: it runs its darwin hypervisor's architecture on
    // Linux.
    #[test]
    fn guest_takes_its_hypervisors_architecture_on_linux() {
        let guest = |system: &str| {
            with_darwin("log = \"a\"") + &format!("[hosts.dev]\nsystem = {{ {system} }}\n")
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
        let desktop = parse(&guest(
            "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\", displays = 2",
        ))
        .expect("a guest with two displays");
        assert!(
            matches!(&desktop.hosts[&name("dev")].machine, Machine::Guest(guest) if guest.displays == 2)
        );
        assert!(
            matches!(&unshared.hosts[&name("dev")].machine, Machine::Guest(guest) if guest.displays == 0)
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
                "a relative path of plain components",
            ),
            (
                "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\", shares = [\"/etc\"]",
                "a relative path of plain components",
            ),
            (
                "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\", displays = -1",
                "expected u32",
            ),
            (
                "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\", displays = 4294967296",
                "expected u32",
            ),
            (
                "hypervisor = \"laptop\", memory = \"1GiB\", disk = \"1GiB\", displays = true",
                "expected u32",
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
        let host = |keys: &str| with_darwin("log = \"a\"") + &format!("[hosts.dev]\n{keys}\n");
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

    // `[defaults]` come before a host's own modules and users, and a name in both is refused.
    #[test]
    fn defaults_come_before_the_hosts_own() {
        let defaults = "[defaults]\nmodules = [\"base\"]\nusers = [\"dyl\"]\n[roles]";
        let text = with("log = \"a\"").replacen("[roles]", defaults, 1);
        let text = text.replacen(
            "[hosts.b]",
            "[hosts.b]\nmodules = [\"shell\"]\nusers = [\"sam\"]",
            1,
        );
        let document = parse(&text).expect("the declaration");
        let modules = |host: &str| -> Vec<&str> {
            let host = &document.hosts[&name(host)];
            host.modules.iter().map(ModuleName::as_str).collect()
        };
        assert_eq!(modules("a"), ["base"]);
        assert_eq!(modules("b"), ["base", "shell"]);
        let users: Vec<_> = document.hosts[&name("b")]
            .users
            .iter()
            .map(UserName::as_str)
            .collect();
        assert_eq!(users, ["dyl", "sam"]);

        let twice = text.replacen("modules = [\"shell\"]", "modules = [\"base\"]", 1);
        let refusal = chain(&parse(&twice).expect_err("a module twice"));
        assert!(
            refusal.contains("duplicate `base` in `modules` of host `b`"),
            "{refusal}"
        );
    }

    // `[defaults] state-version` gives each class its own; a host's own overrides it, and a class
    // with none leaves its hosts as they state themselves.
    #[test]
    fn defaults_state_a_version_for_each_class() {
        let text = |defaults: &str| {
            let text = with_darwin("log = \"a\"").replacen(
                "[roles]",
                &format!("[defaults]\n{defaults}\n[roles]"),
                1,
            );
            text.replacen("[hosts.b]", "[hosts.b]\nstate-version = \"26.11\"", 1)
        };
        let release = |release: &str| Some(StateVersion::Release(release.to_owned()));
        let document = parse(&text("state-version = { nixos = \"27.05\", darwin = 6 }"))
            .expect("the declaration");
        let version = |host: &str| document.hosts[&name(host)].state_version.clone();
        assert_eq!(version("a"), release("27.05"));
        assert_eq!(version("b"), release("26.11"));
        assert_eq!(version("laptop"), Some(StateVersion::Number(6)));

        let document = parse(&text("state-version = { darwin = 6 }")).expect("the declaration");
        assert_eq!(document.hosts[&name("a")].state_version, None);
        assert_eq!(document.hosts[&name("b")].state_version, release("26.11"));
        assert_eq!(
            document.hosts[&name("laptop")].state_version,
            Some(StateVersion::Number(6))
        );

        let document = parse(&text("")).expect("the declaration");
        assert_eq!(document.hosts[&name("laptop")].state_version, None);

        let refusal = chain(&parse(&text("state-version = { freebsd = 1 }")).expect_err("a key"));
        assert!(refusal.contains("unknown field `freebsd`"), "{refusal}");
    }

    // A cloud host's `system` is a table of its project, zone, machine type and disk, and it
    // builds for its machine type's architecture on Linux. A host states no ports: its
    // firewall's are its system's.
    #[test]
    fn cloud_host_states_its_instance_as_its_system() {
        let host = |keys: &str| with_darwin("log = \"a\"") + &format!("[hosts.forge]\n{keys}\n");
        let instance = "system = { project = \"acme-infra\", zone = \"us-central1-a\", \
                        machine-type = \"c4a-standard-4\", disk = \"100GiB\" }";
        let document = parse(&host(instance)).expect("a cloud host");
        let Machine::Cloud(cloud) = document.machine(&name("forge")).expect("a machine") else {
            panic!("an instance");
        };
        assert_eq!(cloud.project(), "acme-infra");
        assert_eq!(cloud.zone().to_string(), "us-central1-a");
        assert_eq!(cloud.machine_type(), "c4a-standard-4");
        assert_eq!(cloud.disk(), 100);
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
            with("log = \"a\"").replacen("[hosts.b]", &host, 1)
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
        let text = with_darwin("log = \"a\"")
            + "[hosts.guest]\nsystem = { hypervisor = \"laptop\", memory = \"1GiB\", disk = \"8GiB\" }\n\
               [hosts.forge]\nsystem = { project = \"p\", zone = \"us-central1-a\", \
               machine-type = \"c4a-standard-4\", disk = \"100GiB\" }\n";
        let document = parse(&text).expect("the declaration");
        let kind = |host: &str| document.hosts[&name(host)].machine.to_string();
        let kinds = ["laptop", "a", "guest", "forge"].map(kind);
        assert_eq!(kinds, ["macOS", "aarch64-linux", "laptop", "GCP"]);
    }

    // A cloud host states its project, or takes `[defaults] project`; one that states neither is
    // refused by name.
    #[test]
    fn a_cloud_host_takes_the_clusters_project() {
        let instance = "system = { zone = \"us-central1-a\", machine-type = \"c4a-standard-4\", \
                        disk = \"100GiB\" }";
        let hosts = format!(
            "[hosts.forge]\n{instance}\n[hosts.edge]\n{}\n",
            instance.replace("{ zone", "{ project = \"other\", zone")
        );
        let project = |text: &str, host: &str| {
            let document = parse(text).expect("the declaration");
            let Machine::Cloud(cloud) = document.machine(&name(host)).expect("a machine") else {
                panic!("an instance");
            };
            cloud.project().to_owned()
        };
        let text = with("log = \"a\"").replacen(
            "[roles]",
            "[defaults]\n            project = \"acme-infra\"\n            [roles]",
            1,
        ) + &hosts;
        assert_eq!(project(&text, "forge"), "acme-infra");
        assert_eq!(project(&text, "edge"), "other");
        let refusal = chain(&parse(&(with("log = \"a\"") + &hosts)).expect_err("no project"));
        assert!(
            refusal.contains("missing `project` of cloud host `forge`"),
            "{refusal}"
        );
    }

    // A host's name may begin with a digit, as a table's key and as a role's host.
    #[test]
    fn host_name_may_begin_with_a_digit() {
        let text = with("log = \"012\"").replacen("[hosts.a]", "[hosts.012]", 1);
        let document = parse(&text).expect("the declaration");
        assert_eq!(*document.roles.log(), name("012"));
        assert_eq!(document.platform(&name("012")), Platform::Aarch64Linux);
    }

    #[test]
    fn declaration_refuses_what_its_grammar_does_not_name() {
        let base = with("log = \"a\"");
        for (from, to, named) in [
            (
                "[roles]",
                "repositories = 1\n[roles]",
                "unknown field `repositories`",
            ),
            (
                "[roles]",
                "state-version = \"26.11\"\n[roles]",
                "unknown field `state-version`",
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
        let base = with("log = \"a\"");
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
