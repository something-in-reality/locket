//! [`Manifest`], a locket's file parsed and validated, and where a locket's files are.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use identity::{Name, RelayUrl, file};
use nix::{FileSystemObject, FlakeRef};
use serde::de::{Error as _, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::error::{Error, Result};
use crate::host::{Class, Declared, StateVersion};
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

/// A locket's file, `locket.toml` or `chain/<name>.toml`, parsed and validated, with the
/// directory it sits in as [`directory`](crate::directory) reads it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Manifest {
    /// The locket's name.
    pub(crate) name: Name,
    /// The locket's file, relative to the top of its directory.
    pub(crate) file: PathBuf,
    /// The top of its directory.
    pub(crate) top: PathBuf,
    /// The locket's file, parsed.
    pub(crate) document: Document,
    /// The locket's directory, less what its ignore files exclude.
    pub(crate) directory: FileSystemObject,
}

/// A locket's file as written: `[locket]`, `[roles]`, and `[hosts.<host>]` for each host.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    pub(crate) locket: Locket,
    pub(crate) roles: Roles,
    #[serde(default)]
    pub(crate) hosts: BTreeMap<Name, Declared>,
    /// `[defaults]`, refused with what states each of its keys.
    #[serde(default, deserialize_with = "refuse_defaults")]
    defaults: (),
}

/// Refuses `[defaults]`, naming what states each of its keys.
fn refuse_defaults<'de, D: Deserializer<'de>>(_: D) -> std::result::Result<(), D::Error> {
    Err(D::Error::custom(
        "unsupported `[defaults]`: each host states its own `modules` and `users`, and the \
         locket `[locket] state-version`",
    ))
}

/// `[roles]`: `store`, the hosts that hold the log and the blob store, the first leading the log.
/// Every other role is a NixOS option of the host that holds it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Roles {
    #[serde(deserialize_with = "role")]
    pub(crate) store: Vec<Name>,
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
#[derive(Debug, Clone, PartialEq, Deserialize)]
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
    /// The modules whose parts' `locket` module states what the locket requires beside its
    /// hosts.
    #[serde(default)]
    pub(crate) modules: Vec<ModuleName>,
}

impl Document {
    /// Checks the relations the types cannot state.
    fn validate(&self) -> Result<()> {
        let store = &self.roles.store;
        if store.is_empty() {
            return Err(Error::declared("missing host of role `store`"));
        }
        let mut seen = BTreeSet::new();
        if let Some(twice) = store.iter().find(|host| !seen.insert(*host)) {
            return Err(Error::declared(format!(
                "duplicate host `{twice}` in role `store`"
            )));
        }
        if let Some(host) = store.iter().find(|host| !self.hosts.contains_key(*host)) {
            return Err(Error::declared(format!(
                "unknown host `{host}` in role `store`"
            )));
        }
        let class = |declared: &Declared| Class::from(declared.system);
        let darwin = self.hosts.iter().find(|(_, d)| class(d) == Class::Darwin);
        if let (None, Some((host, _))) = (&self.locket.nix_darwin, darwin) {
            return Err(Error::declared(format!(
                "missing `nix-darwin` in `[locket]` for Mac `{host}`"
            )));
        }
        let classes: BTreeSet<Class> = self.hosts.values().map(class).collect();
        if let Some(class) = [Class::Nixos, Class::Darwin].into_iter().find(|class| {
            self.locket.state_version.of(*class).is_some() && !classes.contains(class)
        }) {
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
            let mut seen = BTreeSet::new();
            let mut named = modules.chain(users);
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
            top,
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
    use nix::Platform;

    use super::*;
    use crate::error::render;

    fn parse(text: &str) -> Result<Document> {
        Document::parse(text, Path::new("chain/dev.toml"))
    }

    // A refusal and its causes, joined.
    fn chain(error: &Error) -> String {
        std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source())
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": ")
    }

    // A locket with `roles`, three NixOS hosts and a Mac: `a` on aarch64, `b` and `c` on x86_64.
    fn with(roles: &str) -> String {
        format!(
            r#"
            [locket]
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
            nix-darwin = "github:nix-darwin/nix-darwin"
            [roles]
            {roles}
            [hosts.a]
            system = "aarch64-linux"
            [hosts.b]
            system = "x86_64-linux"
            [hosts.c]
            system = "x86_64-linux"
            [hosts.laptop]
            system = "aarch64-darwin"
            "#
        )
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    #[test]
    fn store_names_its_hosts_once_each() {
        let document = parse(&with(r#"store = ["a", "laptop"]"#)).expect("the locket");
        assert_eq!(document.roles.store, [name("a"), name("laptop")]);
        for (roles, named) in [
            ("store = []", "missing host of role `store`"),
            (
                "store = \"a\"",
                "unsupported host `a`: expected a list, `[\"a\"]`",
            ),
            (
                "store = [\"a\", \"b\", \"a\"]",
                "duplicate host `a` in role `store`",
            ),
            (
                "store = [\"ghost\"]",
                "unknown host `ghost` in role `store`",
            ),
            (
                "store = [\"a\"]\nbuilder = [\"b\"]",
                "unknown field `builder`",
            ),
            (
                "store = [\"a\"]\ngateway = [\"b\"]",
                "unknown field `gateway`",
            ),
            ("builder = [\"a\"]", "unknown field `builder`"),
        ] {
            let refusal = chain(&parse(&with(roles)).expect_err(roles));
            assert!(refusal.contains(named), "{roles}: {refusal}");
        }
    }

    // A host states its platform and, where a driver makes it, its machine as a table under the
    // driver's kind, which the core hands over unread.
    #[test]
    fn a_host_states_its_platform_and_its_machine_under_a_kind() {
        let host = |keys: &str| with("store = [\"a\"]") + &format!("[hosts.dev]\n{keys}\n");
        let text = host(
            "system = \"aarch64-linux\"\n\
             machine = { hypervisor = { host = \"laptop\", memory = \"12GiB\" } }",
        );
        let document = parse(&text).expect("a guest");
        let dev = &document.hosts[&name("dev")];
        assert_eq!(dev.system, Platform::Aarch64Linux);
        let machine = dev.machine.as_ref().expect("a machine");
        assert_eq!(machine.kind, "hypervisor");
        assert_eq!(machine.value["memory"].as_str(), Some("12GiB"));
        assert_eq!(document.hosts[&name("a")].machine, None);
        for (keys, named) in [
            ("users = []", "missing field `system`"),
            ("system = { hypervisor = \"laptop\" }", "expected a string"),
            ("system = \"riscv64-linux\"", "`aarch64-darwin`"),
            (
                "system = \"aarch64-linux\"\nmachine = { a = { }, b = { } }",
                "expected one kind holding a table",
            ),
            (
                "system = \"aarch64-linux\"\nmachine = { a = 1 }",
                "expected one kind holding a table",
            ),
            (
                "system = \"aarch64-linux\"\napps = [\"hello\"]",
                "unknown field `apps`",
            ),
            (
                "system = \"aarch64-linux\"\nmodules = [\"apps/alt\"]",
                "a module's name",
            ),
            (
                "system = \"aarch64-linux\"\nusers = [\"root\"]",
                "other than `root`",
            ),
            (
                "system = \"aarch64-linux\"\nusers = [\"dyl\", \"dyl\"]",
                "duplicate `dyl` in `users` of host `dev`",
            ),
            (
                "system = \"aarch64-linux\"\ndescription = \" \"",
                "one non-empty line",
            ),
            (
                "system = \"aarch64-linux\"\nstate-version = \"26.11\"",
                "the locket states each class's",
            ),
        ] {
            let refusal = chain(&parse(&host(keys)).expect_err(keys));
            assert!(refusal.contains(named), "{keys}: {refusal}");
        }
    }

    // `[locket]` states the inputs, the relay, a state version per class the locket has, its own
    // modules.
    #[test]
    fn locket_states_inputs_versions_and_modules() {
        let base = with("store = [\"a\"]");
        let text = base.replacen(
            "[roles]",
            "relay = \"https://relay.example.org\"\n\
             state-version = { nixos = \"26.11\", darwin = 6 }\n\
             modules = [\"zones\"]\n[roles]",
            1,
        );
        let locket = parse(&text).expect("the locket").locket;
        assert_eq!(
            locket.relay.as_ref().map(|relay| relay.as_str()),
            Some("https://relay.example.org/")
        );
        let mut rendered = String::new();
        for (from, to) in [
            ("[roles]", "modules = [\"zones\", \"zones\"]\n[roles]"),
            ("nix-darwin = \"github:nix-darwin/nix-darwin\"\n", ""),
        ] {
            let refusal = parse(&base.replacen(from, to, 1)).expect_err(to);
            rendered.push_str(&format!("{}\n", render(&refusal)));
        }
        let only_linux = base
            .replacen(
                "[hosts.laptop]\n            system = \"aarch64-darwin\"",
                "",
                1,
            )
            .replacen("[roles]", "state-version = { darwin = 6 }\n[roles]", 1);
        rendered.push_str(&render(&parse(&only_linux).expect_err("no Mac")));
        expect![[r#"
            duplicate `zones` in `[locket] modules`
            missing `nix-darwin` in `[locket]` for Mac `laptop`
            unused `darwin` in `[locket] state-version`
              help: the locket has no darwin host"#]]
        .assert_eq(&rendered);
        for (from, to, named) in [
            ("[roles]", "[defaults]\n[roles]", "unsupported `[defaults]`"),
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
                "relay = \"relay.example.org\"\n[roles]",
                "relative URL without a base",
            ),
        ] {
            let refusal = chain(&parse(&base.replacen(from, to, 1)).expect_err(to));
            assert!(refusal.contains(named), "{to}: {refusal}");
        }
    }

    // A locket's name is its `locket.toml`'s `name` or its file's stem in `chain/`, never `chain`.
    #[test]
    fn a_locket_is_named_by_its_file() {
        let top = Path::new("/top");
        let (named, at) = locate(&top.join(LOCKET), Some(&name("home"))).expect("locket.toml");
        assert_eq!((named, at.as_path()), (name("home"), top));
        let (named, at) = locate(&top.join("chain/dev.toml"), None).expect("a chain's");
        assert_eq!((named, at.as_path()), (name("dev"), top));
        for (path, stated) in [
            ("/top/locket.toml", None),
            ("/top/chain/dev.toml", Some(name("other"))),
            ("/top/chain/chain.toml", None),
            ("/top/other.toml", None),
        ] {
            let refusal = locate(Path::new(path), stated.as_ref()).expect_err(path);
            assert!(
                matches!(refusal, Error::Declared { .. }),
                "{path}: {refusal}"
            );
        }
        assert_eq!(
            lock(Path::new("chain/dev.toml")),
            Path::new("chain/dev.lock")
        );
        assert_eq!(chained(&name("dev")), Path::new("chain/dev.toml"));
    }
}
