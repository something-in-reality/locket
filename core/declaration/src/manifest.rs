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
/// breaks the grammar, and [`Error::Name`] or [`Error::Reserved`] when a locket's name is invalid
/// or `chain`.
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
            return Err(Error::NoStore);
        }
        let mut seen = BTreeSet::new();
        if let Some(twice) = store.iter().find(|host| !seen.insert(*host)) {
            return Err(Error::StoreTwice {
                host: twice.clone(),
            });
        }
        if let Some(host) = store.iter().find(|host| !self.hosts.contains_key(*host)) {
            return Err(Error::UnknownStore { host: host.clone() });
        }
        let class = |declared: &Declared| Class::from(declared.system);
        let darwin = self.hosts.iter().find(|(_, d)| class(d) == Class::Darwin);
        if let (None, Some((host, _))) = (&self.locket.nix_darwin, darwin) {
            return Err(Error::NoDarwin { host: host.clone() });
        }
        let classes: BTreeSet<Class> = self.hosts.values().map(class).collect();
        if let Some(class) = [Class::Nixos, Class::Darwin].into_iter().find(|class| {
            self.locket.state_version.of(*class).is_some() && !classes.contains(class)
        }) {
            return Err(Error::UnusedVersion { class });
        }
        let mut seen = BTreeSet::new();
        if let Some(twice) = self.locket.modules.iter().find(|name| !seen.insert(*name)) {
            return Err(Error::ModuleTwice {
                module: twice.as_str().to_owned(),
            });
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
                return Err(Error::ImportTwice {
                    host: host.clone(),
                    key,
                    name: twice.to_owned(),
                });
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
    let path_ = || path.to_owned();
    let (name, top) = if path.file_name().is_some_and(|name| name == LOCKET) {
        let name = stated.ok_or_else(|| Error::Unnamed { path: path_() })?;
        (name.clone(), path.parent())
    } else if let Some(stem) = stem(path) {
        let name: Name =
            (stem.to_str().unwrap_or_default().parse()).map_err(|source| Error::Name {
                path: path_(),
                source,
            })?;
        if let Some(stated) = stated.filter(|stated| **stated != name) {
            return Err(Error::Mismatched {
                path: path_(),
                stated: stated.clone(),
            });
        }
        (name, path.parent().and_then(Path::parent))
    } else {
        return Err(Error::LocketPath { path: path_() });
    };
    if name.as_str() == CHAIN {
        return Err(Error::Reserved { path: path_() });
    }
    let top = top.ok_or_else(|| Error::LocketPath { path: path_() })?;
    Ok((name, top.to_owned()))
}

impl Manifest {
    /// Reads the locket file at `path`, `locket.toml` or `chain/<name>.toml`, without its
    /// directory, and returns the locket's name and parsed file.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, [`Error::Toml`] if it breaks the grammar, the
    /// refusal of its path or name ([`Error::LocketPath`], [`Error::Unnamed`], [`Error::Name`],
    /// [`Error::Mismatched`], [`Error::Reserved`]), and of a relation it breaks
    /// ([`Error::NoStore`] and those after it).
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
    /// [`Error::Toml`] if the file breaks the grammar, and the refusals of
    /// [`read`](Manifest::read).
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

    // The locket of `with`, with `keys` added to `[locket]`.
    fn locket_with(keys: &str) -> String {
        with("store = [\"a\"]").replacen("[roles]", &format!("{keys}\n[roles]"), 1)
    }

    // The locket of `with`, with a host `dev` of `keys`.
    fn host_with(keys: &str) -> String {
        with("store = [\"a\"]") + &format!("[hosts.dev]\n{keys}\n")
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    // `[roles]` names `store` alone, a list of declared hosts, each once.
    #[test]
    fn store_names_declared_hosts_once_each() {
        let document = parse(&with(r#"store = ["a", "laptop"]"#)).expect("the locket");
        assert_eq!(document.roles.store, [name("a"), name("laptop")]);
        for roles in [
            "store = \"a\"",
            "store = [\"a\"]\nbuilder = [\"b\"]",
            "store = [\"a\"]\ngateway = [\"b\"]",
            "builder = [\"a\"]",
        ] {
            let refusal = parse(&with(roles)).expect_err(roles);
            assert!(matches!(refusal, Error::Toml { .. }), "{roles}: {refusal}");
        }
        let refused = |roles: &str| parse(&with(roles)).expect_err(roles);
        assert!(matches!(refused("store = []"), Error::NoStore));
        assert!(matches!(
            refused("store = [\"a\", \"b\", \"a\"]"),
            Error::StoreTwice { host } if host == name("a")
        ));
        assert!(matches!(
            refused("store = [\"ghost\"]"),
            Error::UnknownStore { host } if host == name("ghost")
        ));
    }

    // A host states its platform and, where a driver makes it, its machine as a table under the
    // driver's kind, which the core hands over unread.
    #[test]
    fn host_states_its_platform_and_its_machine_under_a_kind() {
        let text = host_with(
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
        for keys in [
            "users = []",
            "system = { hypervisor = \"laptop\" }",
            "system = \"riscv64-linux\"",
            "system = \"aarch64-linux\"\nmachine = { a = { }, b = { } }",
            "system = \"aarch64-linux\"\nmachine = { a = 1 }",
            "system = \"aarch64-linux\"\napps = [\"hello\"]",
            "system = \"aarch64-linux\"\nmodules = [\"apps/alt\"]",
            "system = \"aarch64-linux\"\nusers = [\"root\"]",
            "system = \"aarch64-linux\"\ndescription = \" \"",
            "system = \"aarch64-linux\"\nstate-version = \"26.11\"",
        ] {
            let refusal = parse(&host_with(keys)).expect_err(keys);
            assert!(matches!(refusal, Error::Toml { .. }), "{keys}: {refusal}");
        }
    }

    // `[locket]` states the inputs, the relay, a state version per class the locket has, and its
    // own modules; no other key.
    #[test]
    fn locket_states_inputs_versions_and_modules() {
        let text = locket_with(
            "relay = \"https://relay.example.org\"\n\
             state-version = { nixos = \"26.11\", darwin = 6 }\n\
             modules = [\"zones\"]",
        );
        let locket = parse(&text).expect("the locket").locket;
        assert_eq!(
            locket.relay.as_ref().map(|relay| relay.as_str()),
            Some("https://relay.example.org/")
        );
        assert_eq!(
            locket.modules,
            [ModuleName::try_from(String::from("zones")).expect("a module")]
        );
        assert_eq!(
            locket.state_version,
            StateVersions {
                nixos: Some(String::from("26.11")),
                darwin: Some(6),
            }
        );
        for keys in [
            "[defaults]",
            "repositories = 1",
            "state-version = { freebsd = 1 }",
            "relay = \"relay.example.org\"",
        ] {
            let refusal = parse(&locket_with(keys)).expect_err(keys);
            assert!(matches!(refusal, Error::Toml { .. }), "{keys}: {refusal}");
        }
    }

    // A relation the file breaks is refused naming the key and what it names, and its help where
    // the fix is elsewhere.
    #[test]
    fn broken_relation_names_its_key() {
        let darwin = "nix-darwin = \"github:nix-darwin/nix-darwin\"\n";
        let mac = "[hosts.laptop]\n            system = \"aarch64-darwin\"";
        let refusals: Vec<Error> = [
            with("store = []"),
            with("store = [\"a\", \"b\", \"a\"]"),
            with("store = [\"ghost\"]"),
            locket_with("modules = [\"zones\", \"zones\"]"),
            with("store = [\"a\"]").replacen(darwin, "", 1),
            locket_with("state-version = { darwin = 6 }").replacen(mac, "", 1),
            host_with("system = \"aarch64-linux\"\nusers = [\"dyl\", \"dyl\"]"),
        ]
        .iter()
        .map(|text| parse(text).expect_err(text))
        .collect();
        assert!(
            matches!(
                refusals.as_slice(),
                [
                    Error::NoStore,
                    Error::StoreTwice { .. },
                    Error::UnknownStore { .. },
                    Error::ModuleTwice { .. },
                    Error::NoDarwin { .. },
                    Error::UnusedVersion {
                        class: Class::Darwin
                    },
                    Error::ImportTwice { key: "users", .. },
                ]
            ),
            "{refusals:?}"
        );
        let rendered: Vec<String> = refusals.iter().map(render).collect();
        expect![[r#"
            missing host of role `store`
            duplicate host `a` in role `store`
            unknown host `ghost` in role `store`
            duplicate `zones` in `[locket] modules`
            missing `nix-darwin` in `[locket]` for Mac `laptop`
            unused `darwin` in `[locket] state-version`
              help: the locket has no darwin host
            duplicate `dyl` in `users` of host `dev`"#]]
        .assert_eq(&rendered.join("\n"));
    }

    // A locket's name is its `locket.toml`'s `name` or its file's stem in `chain/`, never `chain`.
    #[test]
    fn locket_is_named_by_its_file() {
        let top = Path::new("/top");
        let (named, at) = locate(&top.join(LOCKET), Some(&name("home"))).expect("locket.toml");
        assert_eq!((named, at.as_path()), (name("home"), top));
        let (named, at) = locate(&top.join("chain/dev.toml"), None).expect("a chain's");
        assert_eq!((named, at.as_path()), (name("dev"), top));
        let refused = |path: &str, stated: Option<Name>| {
            locate(Path::new(path), stated.as_ref()).expect_err(path)
        };
        assert!(matches!(
            refused("/top/locket.toml", None),
            Error::Unnamed { .. }
        ));
        assert!(matches!(
            refused("/top/chain/dev.toml", Some(name("other"))),
            Error::Mismatched { stated, .. } if stated == name("other")
        ));
        assert!(matches!(
            refused("/top/chain/chain.toml", None),
            Error::Reserved { .. }
        ));
        assert!(matches!(
            refused("/top/other.toml", None),
            Error::LocketPath { .. }
        ));
        assert!(matches!(
            refused("/top/chain/Dev.toml", None),
            Error::Name { .. }
        ));
        assert_eq!(
            lock(Path::new("chain/dev.toml")),
            Path::new("chain/dev.lock")
        );
        assert_eq!(chained(&name("dev")), Path::new("chain/dev.toml"));
    }
}
