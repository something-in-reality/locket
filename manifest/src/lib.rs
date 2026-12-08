//! A locket's files as types, what a deploy builds from them, and the [`Declaration`] they state
//! with what was built.
//!
//! `locket.toml`, the locket's, states where things run: the locket's name, its store hosts, the
//! component that issues tokens, each host, and each WebAssembly component's placement.
//!
//! ```toml
//! name = "home"
//! stores = ["exeter"]             # the store hosts, in order: the first leads the log
//! issuer = "authentication"       # optional: the component whose tokens name people
//!
//! [hosts.exeter]
//! platform = "aarch64-linux"
//! modules = ["base", "mail-server"]
//! machine = { google-cloud = { zone = "australia-southeast1-b", type = "c4a-standard-1" } }
//!
//! [hosts.laptop]
//! platform = "aarch64-darwin"
//!
//! [components.site]
//! source = "site"                 # an input of the locket's flake; none for a component of the release
//! hosts = ["exeter"]
//! names = ["example.org"]
//! access = ["public"]             # `public`, an address, or `@` and a domain
//! settings = { greeting = "hello" }
//! secrets = ["token"]             # sealed in the locket, to each host the component runs on
//! ```
//!
//! `component.toml`, the component's, beside its `world.wit`, states what it requires: its memory,
//! the grants its imports need, and each topic it produces with what the topic keeps.
//!
//! ```toml
//! memory = "64 MiB"
//!
//! [grants]
//! filesystem = { "/var/lib/site" = "read", "uploads" = "write" }
//! state = true
//! sockets = { listen = [8080], connect = ["127.0.0.1:5432"] }
//! http = ["api.example.org"]
//! proc = ["git"]
//! key = true
//! topics = { "verify:proof" = ["read", "watch"], "verify:request" = ["produce"] }
//! containers = { "verify:proofs" = "read" }
//!
//! [topics."verify:request"]       # a topic this component produces
//! keep = "30 days"                # `every`, `newest`, or a period
//! ```
//!
//! A `filesystem` grant names a path, or a setting in place of one: the directory the setting
//! holds, a value of `locket.toml` or a setting the `locket` command gives
//! ([`locket::setting::is_commands`]).
//!
//! A host's `modules` name directories of the locket's `modules/`; a host with none is one locket
//! does not switch. A key either file does not know is refused, and a refusal names its key.
//! The files place no native component: [`declare`] places each on every host, and the command's
//! own on the hosts of the component that exports `locket:deploy/deploy`.
//! [`Build::of`] returns what a deploy builds and shows first; [`declare`] joins the two files
//! with each component's world and what exists.

use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use identity::Name;
use jiff::{Span, SpanRelativeTo};
use locket::blob::Object;
use locket::declaration::{
    self, Access, Declaration, Grants, Issuer, Keep, Machine, Mode, Platform, Problem, Setting,
    Sockets, Source, Use, World,
};
use locket::interface::{DEPLOY, HTTP_HANDLER};
use locket::{native, nix, setting};
use serde::Deserialize;
use serde::de::{self, DeserializeOwned, Deserializer};

/// A locket's `locket.toml`: where things run.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The locket's name, under which the key derives the locket's seed.
    pub name: Name,
    /// The store hosts, in order: the first leads the log.
    pub stores: Vec<Name>,
    /// The component whose tokens name people; `None` for a locket no person signs in to.
    #[serde(default)]
    pub issuer: Option<Name>,
    /// Each host, by name.
    #[serde(default)]
    pub hosts: BTreeMap<Name, Host>,
    /// Each WebAssembly component the locket places, by name.
    #[serde(default)]
    pub components: BTreeMap<Name, Component>,
}

/// A host as `locket.toml` states it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// What it runs on.
    #[serde(deserialize_with = "word")]
    pub platform: Platform,
    /// The modules its system is evaluated from, by their directories in `modules/`; `None` for a
    /// host locket does not switch.
    #[serde(default)]
    pub modules: Option<Vec<String>>,
    /// The component that makes its machine, and that component's settings for it; `None` for a
    /// machine that exists.
    #[serde(default, deserialize_with = "machine")]
    pub machine: Option<Machine>,
}

/// A component as `locket.toml` places it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// The input of the locket's flake that builds it; `None` for a component of locket's release.
    #[serde(default)]
    pub source: Option<String>,
    /// The hosts it runs on, one instance each.
    pub hosts: Vec<Name>,
    /// The DNS names it serves.
    #[serde(default)]
    pub names: Vec<String>,
    /// Who may open those names.
    #[serde(default, deserialize_with = "words")]
    pub access: Vec<Access>,
    /// Its settings, each a value.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// Its secrets: settings sealed in the locket to each host it runs on.
    #[serde(default)]
    pub secrets: Vec<String>,
}

/// A component's `component.toml`: what it requires.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    /// The most memory an instance of it holds, in bytes, stated as a size: `64 MiB`.
    #[serde(deserialize_with = "memory")]
    pub memory: u64,
    /// What its imports reach.
    #[serde(default, deserialize_with = "grants")]
    pub grants: Grants,
    /// Each topic it produces, by name, and what the topic keeps.
    #[serde(default, deserialize_with = "topics")]
    pub topics: BTreeMap<String, Keep>,
}

/// What the files state of one component, read from its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stated {
    /// Its world, from its `world.wit`.
    pub world: World,
    /// Its `component.toml`.
    pub requirements: Requirements,
}

/// The locket's sealed secrets: by component and secret, the secret sealed to each host, by the
/// host's name, as [`Setting::Sealed`] holds it.
pub type Sealed = BTreeMap<(String, String), BTreeMap<String, Vec<u8>>>;

/// What a deploy builds before it declares, and the names it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// Each host with modules, by name, and its modules: the systems to build.
    pub systems: BTreeMap<String, Vec<String>>,
    /// Each WebAssembly component, by name, and the input of the locket's flake that builds it:
    /// `None` for a component of locket's release.
    pub sources: BTreeMap<String, Option<String>>,
    /// Each DNS name a component serves.
    pub names: Vec<String>,
    /// The hosts every name points at: those of the components whose world imports
    /// `wasi:http/handler`.
    pub edge: Vec<String>,
}

/// What exists beside the files: what the command derives, and what is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    /// One more than the declaration this replaces.
    pub serial: u64,
    /// Each host's endpoint key, which the command derives.
    pub hosts: BTreeMap<String, [u8; 32]>,
    /// The system each host runs, by its name; a host it lacks runs its image as it is.
    pub systems: BTreeMap<String, nix::StorePath>,
    /// The WebAssembly of each component that exists: each of the release, and each built.
    pub sources: BTreeMap<String, Object>,
    /// The keys of the component that issues tokens: one for each host it runs on.
    pub issuer: Vec<[u8; 32]>,
    /// The settings the `locket` command gives ([`locket::setting::is_commands`]), by name.
    pub settings: BTreeMap<String, String>,
}

/// Why the files state no declaration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A file is not TOML.
    #[error("invalid TOML at line {line}: {message}")]
    Syntax {
        /// The line, from 1, the parse stopped at.
        line: usize,
        /// What the parse refused.
        message: String,
    },
    /// A key holds what its grammar refuses, or a file holds a key it does not know.
    #[error("invalid `{key}`: {message}")]
    Value {
        /// The key, as `hosts.exeter.platform`; the file's name for its top level.
        key: String,
        /// What the grammar expects, and what the key holds.
        message: String,
    },
    /// `locket.toml` states no store host.
    #[error("no store host is stated")]
    NoStores,
    /// `locket.toml` places a native component, which locket places itself.
    #[error("`{0}` is a native component, which the files do not place")]
    Native(String),
    /// A component of `locket.toml` has no world or requirements.
    #[error("`{0}` states no world or requirements")]
    Unstated(String),
    /// A topic is stated twice: by two components, or by a component and locket itself.
    #[error("the topic `{0}` is stated twice")]
    StatedTwice(String),
    /// A component names one setting as a value and as a secret.
    #[error("`{component}` states `{setting}` as a setting and as a secret")]
    SettingAndSecret {
        /// The component.
        component: String,
        /// The setting.
        setting: String,
    },
    /// A component states, as a setting or a secret, a setting the kernel or the `locket` command
    /// gives ([`locket::setting`]).
    #[error("`{component}` states `{setting}`, which locket sets")]
    Reserved {
        /// The component.
        component: String,
        /// The setting.
        setting: String,
    },
    /// A component's secret is not sealed to a host it runs on.
    #[error("`{component}`'s secret `{secret}` is not sealed to `{host}`")]
    Unsealed {
        /// The component.
        component: String,
        /// The secret.
        secret: String,
        /// The host.
        host: String,
    },
    /// A host has no key in what exists.
    #[error("`{0}` has no key")]
    Unkeyed(String),
    /// A component's `filesystem` grant names a setting that holds no directory: one not set,
    /// or sealed.
    #[error("`{component}` is granted the directory of `{setting}`, which is not set")]
    Unset {
        /// The component.
        component: String,
        /// The setting.
        setting: String,
    },
    /// The issuer is no component of `locket.toml`.
    #[error("the issuer `{0}` is no component")]
    UnknownIssuer(String),
    /// The declaration has a problem that does not depend on the native components the command
    /// adds.
    #[error(transparent)]
    Problem(Problem),
}

impl Manifest {
    /// The file's name in a locket's directory.
    pub const FILE: &'static str = "locket.toml";

    /// Parses the text of a `locket.toml`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Syntax`] for text that is not TOML, and [`Error::Value`] naming the first
    /// key whose value the grammar refuses or that the file does not know.
    ///
    /// # Examples
    ///
    /// ```
    /// use locket_manifest::Manifest;
    ///
    /// let manifest = Manifest::parse(
    ///     "name = \"home\"\nstores = [\"exeter\"]\n[hosts.exeter]\nplatform = \"aarch64-linux\"\n",
    /// )?;
    /// assert_eq!(manifest.name.as_str(), "home");
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    pub fn parse(text: &str) -> Result<Manifest, Error> {
        parse(text, Manifest::FILE)
    }
}

impl Requirements {
    /// The file's name beside a component's `world.wit`.
    pub const FILE: &'static str = "component.toml";

    /// Parses the text of a `component.toml`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Syntax`] for text that is not TOML, and [`Error::Value`] naming the first
    /// key whose value the grammar refuses or that the file does not know.
    ///
    /// # Examples
    ///
    /// ```
    /// use locket_manifest::Requirements;
    ///
    /// let requirements = Requirements::parse("memory = \"64 MiB\"\n[grants]\nproc = [\"git\"]\n")?;
    /// assert_eq!(requirements.memory, 64 << 20);
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    pub fn parse(text: &str) -> Result<Requirements, Error> {
        parse(text, Requirements::FILE)
    }

    /// Returns the grants of the component `component`, whose settings are `settings`: each
    /// `filesystem` grant that names a setting in place of a path granted the directory the
    /// setting holds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unset`] for a setting a grant names that `settings` lacks.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::BTreeMap;
    ///
    /// use locket_manifest::Requirements;
    ///
    /// let requirements = Requirements::parse(
    ///     "memory = \"1 MiB\"\n[grants]\nfilesystem = { \"guests\" = \"write\" }\n",
    /// )?;
    /// let settings = BTreeMap::from([("guests".to_owned(), "/var/lib/guests".to_owned())]);
    /// let grants = requirements.grants("hypervisor", &settings)?;
    /// assert!(grants.filesystem.contains_key("/var/lib/guests"));
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    pub fn grants(
        &self,
        component: &str,
        settings: &BTreeMap<String, String>,
    ) -> Result<Grants, Error> {
        let mut filesystem = BTreeMap::new();
        for (path, &mode) in &self.grants.filesystem {
            let path = if path.starts_with('/') {
                path.clone()
            } else {
                settings.get(path).cloned().ok_or_else(|| Error::Unset {
                    component: component.to_owned(),
                    setting: path.clone(),
                })?
            };
            filesystem.insert(path, mode);
        }
        Ok(Grants {
            filesystem,
            ..self.grants.clone()
        })
    }

    /// Returns the settings the `locket` command gives that the grants name.
    fn commands(&self) -> impl Iterator<Item = &str> {
        let named = self.grants.filesystem.keys().map(String::as_str);
        named.filter(|&setting| setting::is_commands(setting))
    }
}

impl Build {
    /// Returns what a deploy builds and shows before it declares: each host's modules, each
    /// WebAssembly component's source input, and the names with the hosts they point at.
    ///
    /// `components` holds what each component's source states, by name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Native`] for a native component the files place, and [`Error::Unstated`]
    /// for a component `components` lacks.
    pub fn of(manifest: &Manifest, components: &BTreeMap<String, Stated>) -> Result<Build, Error> {
        let mut edge = Vec::new();
        for (name, component) in &manifest.components {
            let world = &stated(components, name.as_str())?.world;
            if world.imports.iter().any(|import| import == HTTP_HANDLER) {
                edge.extend(component.hosts.iter().map(|host| host.as_str().to_owned()));
            }
        }
        edge.sort_unstable();
        edge.dedup();
        Ok(Build {
            systems: manifest
                .hosts
                .iter()
                .filter_map(|(name, host)| Some((name.as_str().to_owned(), host.modules.clone()?)))
                .collect(),
            sources: manifest
                .components
                .iter()
                .map(|(name, component)| (name.as_str().to_owned(), component.source.clone()))
                .collect(),
            names: manifest
                .components
                .values()
                .flat_map(|c| c.names.iter().cloned())
                .collect(),
            edge,
        })
    }
}

/// Returns the declaration the files state, with what exists.
///
/// Each host is stated with its key, and the system `built` names for it, or none. A component
/// whose WebAssembly `built` lacks is not built yet, and is left out. Each of
/// [`native::components`] is placed on every host, with [`Source::Native`], except the
/// command's own ([`native::LOCKET`]), which is placed on the hosts of the components that export
/// `locket:deploy/deploy`. Its grants are the contract's, `blob` reading every container a
/// component is granted, and its `memory` is 0: it holds the kernel's.
/// The declaration's topics are [`locket::keep`] and every topic a component states.
/// `components` holds what each component's source states, by name; `sealed` holds the locket's
/// sealed secrets.
///
/// # Errors
///
/// Returns [`Error::NoStores`] where `stores` is empty, [`Error::Native`] for a native component
/// the files place, [`Error::Unstated`] for a component `components` lacks,
/// [`Error::StatedTwice`] for a topic stated twice, [`Error::SettingAndSecret`] and
/// [`Error::Unsealed`] for a secret that is also a setting or is not sealed to a host of its
/// component, [`Error::Reserved`] for a setting or secret locket sets, [`Error::Unset`] for a
/// grant of a setting's directory that is not set, [`Error::Unkeyed`] for a host `built` has no
/// key of, [`Error::UnknownIssuer`] for an issuer that is no component, and [`Error::Problem`]
/// for the first of the declaration's [`problems`](Declaration::problems).
pub fn declare(
    manifest: &Manifest,
    components: &BTreeMap<String, Stated>,
    sealed: &Sealed,
    built: &Built,
) -> Result<Declaration, Error> {
    if manifest.stores.is_empty() {
        return Err(Error::NoStores);
    }
    let mut topics: BTreeMap<String, Keep> = locket::keep()
        .into_iter()
        .map(|(topic, keep)| (topic.to_owned(), keep))
        .collect();
    let mut placed = BTreeMap::new();
    for (name, component) in &manifest.components {
        let name = name.as_str();
        let stated = stated(components, name)?;
        for (topic, &keep) in &stated.requirements.topics {
            if topics.insert(topic.clone(), keep).is_some() {
                return Err(Error::StatedTwice(topic.clone()));
            }
        }
        let declared = component.declare(name, stated, sealed, built)?;
        if let Some(&source) = built.sources.get(name) {
            let source = Source::Blob(source);
            placed.insert(
                name.to_owned(),
                declaration::Component { source, ..declared },
            );
        }
    }
    let mut deploys: Vec<String> = placed
        .values()
        .filter(|component| {
            component
                .world
                .exports
                .iter()
                .any(|export| export == DEPLOY)
        })
        .flat_map(|component| component.hosts.iter().cloned())
        .collect();
    deploys.sort_unstable();
    deploys.dedup();
    let every: Vec<String> = manifest
        .hosts
        .keys()
        .map(|host| host.as_str().to_owned())
        .collect();
    let containers: BTreeSet<String> = placed
        .values()
        .flat_map(|component| component.grants.containers.keys().cloned())
        .collect();
    for (name, world, grants) in native::components(containers.iter().map(String::as_str)) {
        let hosts = if name == native::LOCKET {
            deploys.clone()
        } else {
            every.clone()
        };
        let component = declaration::Component {
            source: Source::Native,
            world,
            hosts,
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants,
            memory: 0,
        };
        placed.insert(name.to_owned(), component);
    }
    let mut hosts = BTreeMap::new();
    for (name, host) in &manifest.hosts {
        hosts.insert(
            name.as_str().to_owned(),
            host.declare(name.as_str(), built)?,
        );
    }
    let issuer = match &manifest.issuer {
        None => None,
        Some(component) if manifest.components.contains_key(component) => Some(Issuer {
            component: component.as_str().to_owned(),
            keys: built.issuer.clone(),
        }),
        Some(component) => return Err(Error::UnknownIssuer(component.as_str().to_owned())),
    };
    let declared = Declaration {
        locket: manifest.name.as_str().to_owned(),
        serial: built.serial,
        hosts,
        stores: manifest
            .stores
            .iter()
            .map(|host| host.as_str().to_owned())
            .collect(),
        components: placed,
        topics,
        issuer,
    };
    match declared.problems().into_iter().next() {
        Some(problem) => Err(Error::Problem(problem)),
        None => Ok(declared),
    }
}

/// Returns what `components` holds for the component `name` of `locket.toml`, which is no native
/// component.
fn stated<'a>(components: &'a BTreeMap<String, Stated>, name: &str) -> Result<&'a Stated, Error> {
    if native::components([])
        .iter()
        .any(|(native, ..)| *native == name)
    {
        return Err(Error::Native(name.to_owned()));
    }
    components
        .get(name)
        .ok_or_else(|| Error::Unstated(name.to_owned()))
}

impl Host {
    /// Returns the host `name` as the declaration states it, with its key and the system it
    /// runs.
    fn declare(&self, name: &str, built: &Built) -> Result<declaration::Host, Error> {
        let id = *built
            .hosts
            .get(name)
            .ok_or_else(|| Error::Unkeyed(name.to_owned()))?;
        Ok(declaration::Host {
            id,
            platform: self.platform,
            system: built.systems.get(name).cloned(),
            machine: self.machine.clone(),
        })
    }
}

impl Component {
    /// Returns the component `name` as the declaration states it, with what its source states,
    /// its secrets sealed to each of its hosts, and each setting of the `locket` command its
    /// grants name; its source is native until its WebAssembly is set.
    fn declare(
        &self,
        name: &str,
        stated: &Stated,
        sealed: &Sealed,
        built: &Built,
    ) -> Result<declaration::Component, Error> {
        let mut settings: BTreeMap<String, Setting> = self
            .settings
            .iter()
            .map(|(setting, value)| (setting.clone(), Setting::Value(value.clone())))
            .collect();
        for secret in &self.secrets {
            let sealings = sealed.get(&(name.to_owned(), secret.clone()));
            let mut to = BTreeMap::new();
            for host in &self.hosts {
                let host = host.as_str();
                let bytes = sealings
                    .and_then(|sealings| sealings.get(host))
                    .ok_or_else(|| Error::Unsealed {
                        component: name.to_owned(),
                        secret: secret.clone(),
                        host: host.to_owned(),
                    })?;
                to.insert(host.to_owned(), bytes.clone());
            }
            if settings
                .insert(secret.clone(), Setting::Sealed(to))
                .is_some()
            {
                return Err(Error::SettingAndSecret {
                    component: name.to_owned(),
                    setting: secret.clone(),
                });
            }
        }
        let reserved =
            |setting: &&String| setting::is_kernels(setting) || setting::is_commands(setting);
        if let Some(setting) = settings.keys().find(reserved) {
            return Err(Error::Reserved {
                component: name.to_owned(),
                setting: setting.clone(),
            });
        }
        for given in stated.requirements.commands() {
            if let Some(value) = built.settings.get(given) {
                settings.insert(given.to_owned(), Setting::Value(value.clone()));
            }
        }
        let values = settings
            .iter()
            .filter_map(|(setting, value)| match value {
                Setting::Value(value) => Some((setting.clone(), value.clone())),
                Setting::Sealed(_) => None,
            })
            .collect();
        Ok(declaration::Component {
            source: Source::Native,
            world: stated.world.clone(),
            hosts: self
                .hosts
                .iter()
                .map(|host| host.as_str().to_owned())
                .collect(),
            names: self.names.clone(),
            access: self.access.clone(),
            settings,
            grants: stated.requirements.grants(name, &values)?,
            memory: stated.requirements.memory,
        })
    }
}

/// Parses `text` as the file `file`.
fn parse<T: DeserializeOwned>(text: &str, file: &str) -> Result<T, Error> {
    let deserializer = toml::Deserializer::parse(text).map_err(|error| {
        let start = error.span().map_or(0, |span| span.start);
        Error::Syntax {
            line: text
                .bytes()
                .take(start)
                .filter(|&byte| byte == b'\n')
                .count()
                + 1,
            message: error.message().to_owned(),
        }
    })?;
    serde_path_to_error::deserialize(deserializer).map_err(|error| {
        let path = error.path().to_string();
        Error::Value {
            key: if path == "." { file.to_owned() } else { path },
            message: error.inner().message().to_owned(),
        }
    })
}

/// A value the files state as a string of its own grammar.
trait Word: Sized {
    /// What the grammar accepts, as a refusal names it.
    const EXPECTED: &'static str;

    /// Returns the value `text` states, or `None` where the grammar refuses it.
    fn parse(text: &str) -> Option<Self>;
}

impl Word for Platform {
    const EXPECTED: &'static str = "`aarch64-linux`, `x86_64-linux` or `aarch64-darwin`";

    fn parse(text: &str) -> Option<Platform> {
        [
            Platform::Aarch64Linux,
            Platform::X86_64Linux,
            Platform::Aarch64Darwin,
        ]
        .into_iter()
        .find(|platform| platform.as_str() == text)
    }
}

impl Word for Mode {
    const EXPECTED: &'static str = "`read` or `write`";

    fn parse(text: &str) -> Option<Mode> {
        match text {
            "read" => Some(Mode::Read),
            "write" => Some(Mode::Write),
            _ => None,
        }
    }
}

impl Word for Use {
    const EXPECTED: &'static str = "`produce`, `read`, `watch` or `consume`";

    fn parse(text: &str) -> Option<Use> {
        [Use::Produce, Use::Read, Use::Watch, Use::Consume]
            .into_iter()
            .find(|how| how.to_string() == text)
    }
}

impl Word for Keep {
    const EXPECTED: &'static str = "`every`, `newest` or a period, as `30 days`";

    fn parse(text: &str) -> Option<Keep> {
        match text {
            "every" => Some(Keep::Every),
            "newest" => Some(Keep::Newest),
            _ => {
                let period = text.parse::<Span>().ok()?;
                let seconds = period
                    .to_duration(SpanRelativeTo::days_are_24_hours())
                    .ok()?;
                u64::try_from(seconds.as_secs())
                    .ok()
                    .filter(|&seconds| seconds > 0)
                    .map(Keep::Period)
            }
        }
    }
}

impl Word for Access {
    const EXPECTED: &'static str = "`public`, an address, or `@` and a domain";

    fn parse(text: &str) -> Option<Access> {
        match text.split_once('@') {
            None => (text == "public").then_some(Access::Public),
            Some((_, "")) => None,
            Some(("", domain)) => Some(Access::Domain(domain.to_owned())),
            Some(_) => Some(Access::Address(text.to_owned())),
        }
    }
}

impl Word for ByteSize {
    const EXPECTED: &'static str = "a size, as `64 MiB`";

    fn parse(text: &str) -> Option<ByteSize> {
        text.parse().ok()
    }
}

/// A [`Word`], read from a string.
struct Text<T>(T);

impl<'de, T: Word> Deserialize<'de> for Text<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Text<T>, D::Error> {
        let text = String::deserialize(deserializer)?;
        T::parse(&text)
            .map(Text)
            .ok_or_else(|| de::Error::custom(format!("expected {}, found `{text}`", T::EXPECTED)))
    }
}

/// Reads a [`Word`].
fn word<'de, D: Deserializer<'de>, T: Word>(deserializer: D) -> Result<T, D::Error> {
    Text::deserialize(deserializer).map(|Text(value)| value)
}

/// Reads a list of [`Word`]s.
fn words<'de, D: Deserializer<'de>, T: Word>(deserializer: D) -> Result<Vec<T>, D::Error> {
    let words = Vec::<Text<T>>::deserialize(deserializer)?;
    Ok(words.into_iter().map(|Text(value)| value).collect())
}

/// Reads a component's `memory`: a size, in bytes.
fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let size: ByteSize = word(deserializer)?;
    Ok(size.as_u64())
}

/// Reads a host's `machine`: one provider, and its settings.
fn machine<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Machine>, D::Error> {
    let stated = BTreeMap::<String, BTreeMap<String, String>>::deserialize(deserializer)?;
    let mut providers = stated.into_iter();
    match (providers.next(), providers.next()) {
        (Some((provider, settings)), None) => Ok(Some(Machine { provider, settings })),
        _ => Err(de::Error::custom("expected one provider and its settings")),
    }
}

/// Reads a component's `grants`.
fn grants<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Grants, D::Error> {
    /// [`Grants`] as the file states them.
    #[derive(Default, Deserialize)]
    #[serde(default, deny_unknown_fields)]
    struct Table {
        filesystem: BTreeMap<String, Text<Mode>>,
        state: bool,
        sockets: SocketsTable,
        http: Vec<String>,
        proc: Vec<String>,
        key: bool,
        topics: BTreeMap<String, Vec<Text<Use>>>,
        containers: BTreeMap<String, Text<Mode>>,
    }

    /// [`Sockets`] as the file states them.
    #[derive(Default, Deserialize)]
    #[serde(default, deny_unknown_fields)]
    struct SocketsTable {
        listen: Vec<u16>,
        loopback: Vec<u16>,
        connect: Vec<String>,
    }

    let modes = |modes: BTreeMap<String, Text<Mode>>| -> BTreeMap<String, Mode> {
        modes
            .into_iter()
            .map(|(name, Text(mode))| (name, mode))
            .collect()
    };
    let Table {
        filesystem,
        state,
        sockets,
        http,
        proc,
        key,
        topics,
        containers,
    } = Table::deserialize(deserializer)?;
    Ok(Grants {
        filesystem: modes(filesystem),
        state,
        sockets: Sockets {
            listen: sockets.listen,
            loopback: sockets.loopback,
            connect: sockets.connect,
        },
        http,
        proc,
        key,
        topics: topics
            .into_iter()
            .map(|(topic, uses)| (topic, uses.into_iter().map(|Text(how)| how).collect()))
            .collect(),
        containers: modes(containers),
    })
}

/// Reads a component's `topics`: each topic it produces, and what the topic keeps.
fn topics<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, Keep>, D::Error> {
    /// A topic as the file states it.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Topic {
        keep: Text<Keep>,
    }

    let topics = BTreeMap::<String, Topic>::deserialize(deserializer)?;
    Ok(topics
        .into_iter()
        .map(|(topic, Topic { keep: Text(keep) })| (topic, keep))
        .collect())
}

#[cfg(test)]
mod tests {

    use expect_test::expect;
    use locket::interface::{HTTP_HANDLER, KEYVALUE_STORE, KEYVALUE_WATCHER, MESSAGING_PRODUCER};

    use super::*;

    /// `locket.toml` as the design states it.
    const LOCKET: &str = r#"
        name = "home"
        stores = ["exeter"]

        [hosts.exeter]
        platform = "aarch64-linux"
        modules = ["base", "mail-server"]
        machine = { google-cloud = { zone = "australia-southeast1-b", type = "c4a-standard-1" } }

        [hosts.laptop]
        platform = "aarch64-darwin"

        [components.site]
        source = "site"
        hosts = ["exeter"]
        names = ["example.org"]
        access = ["public"]
        settings = { greeting = "hello" }
        secrets = ["token"]
    "#;

    /// `component.toml` as the design states it.
    const COMPONENT: &str = r#"
        memory = "64 MiB"

        [grants]
        filesystem = { "/var/lib/site" = "read" }
        state = true
        sockets = { listen = [8080], loopback = [5000], connect = ["127.0.0.1:5432"] }
        http = ["api.example.org"]
        proc = ["git"]
        key = true
        topics = { "verify:proof" = ["read", "watch"], "verify:request" = ["produce"] }
        containers = { "verify:proofs" = "read" }

        [topics."verify:request"]
        keep = "30 days"
    "#;

    /// The `component.toml` of `site` in the declaration of the tests: it produces, reads and
    /// watches a topic of its own.
    const SITE: &str = r#"
        memory = "64 MiB"

        [grants]
        topics = { "site:visit@1" = ["produce", "read", "watch"] }

        [topics."site:visit@1"]
        keep = "30 days"
    "#;

    const THIRTY_DAYS: u64 = 30 * 24 * 60 * 60;

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn manifest() -> Manifest {
        Manifest::parse(LOCKET).expect("the locket's file")
    }

    /// What `site` states: [`SITE`], and a world that sends to the log and watches.
    fn stated() -> BTreeMap<String, Stated> {
        let world = World {
            imports: vec![KEYVALUE_STORE.into(), MESSAGING_PRODUCER.into()],
            exports: vec![HTTP_HANDLER.into(), KEYVALUE_WATCHER.into()],
        };
        let requirements = Requirements::parse(SITE).expect("a component's file");
        BTreeMap::from([(
            "site".to_owned(),
            Stated {
                world,
                requirements,
            },
        )])
    }

    /// Adds `notes`, a WebAssembly component on `exeter` with an empty world, as stated and built.
    fn notes(
        manifest: &mut Manifest,
        components: &mut BTreeMap<String, Stated>,
        built: &mut Built,
    ) {
        let notes = Component {
            source: Some("notes".into()),
            hosts: vec![name("exeter")],
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            secrets: Vec::new(),
        };
        manifest.components.insert(name("notes"), notes);
        let requirements = Requirements::parse("memory = \"1 MiB\"").expect("a component's file");
        components.insert(
            "notes".into(),
            Stated {
                world: World::default(),
                requirements,
            },
        );
        built.sources.insert("notes".into(), SITE_BLOB);
    }

    /// `site`'s secret `token`, sealed to `exeter`.
    fn sealed() -> Sealed {
        let token = BTreeMap::from([("exeter".to_owned(), vec![7])]);
        Sealed::from([(("site".to_owned(), "token".to_owned()), token)])
    }

    /// `site`'s blob, as built.
    const SITE_BLOB: Object = Object {
        hash: locket::Hash([4; 32]),
        size: 4,
    };

    /// What the command and a build add to [`LOCKET`]: a key for each host, `exeter`'s system,
    /// `site`'s blob and an issuer's key.
    fn built() -> Built {
        Built {
            serial: 1,
            hosts: BTreeMap::from([
                ("exeter".to_owned(), [1; 32]),
                ("laptop".to_owned(), [2; 32]),
            ]),
            systems: BTreeMap::from([("exeter".to_owned(), system())]),
            sources: BTreeMap::from([("site".to_owned(), SITE_BLOB)]),
            issuer: vec![[3; 32]],
            settings: BTreeMap::new(),
        }
    }

    fn system() -> nix::StorePath {
        nix::StorePath("/nix/store/00000000000000000000000000000000-system".into())
    }

    fn refusal(
        manifest: &Manifest,
        components: &BTreeMap<String, Stated>,
        sealed: &Sealed,
        built: &Built,
    ) -> Error {
        declare(manifest, components, sealed, built).expect_err("a refusal")
    }

    #[test]
    fn locket_toml_parses_to_what_it_states() {
        let manifest = manifest();
        assert_eq!((&manifest.name, &manifest.issuer), (&name("home"), &None));
        assert_eq!(manifest.stores, [name("exeter")]);
        let machine = Machine {
            provider: "google-cloud".into(),
            settings: [
                ("zone".into(), "australia-southeast1-b".into()),
                ("type".into(), "c4a-standard-1".into()),
            ]
            .into(),
        };
        let exeter = Host {
            platform: Platform::Aarch64Linux,
            modules: Some(vec!["base".into(), "mail-server".into()]),
            machine: Some(machine),
        };
        let laptop = Host {
            platform: Platform::Aarch64Darwin,
            modules: None,
            machine: None,
        };
        assert_eq!(
            manifest.hosts,
            BTreeMap::from([(name("exeter"), exeter), (name("laptop"), laptop)])
        );
        let site = Component {
            source: Some("site".into()),
            hosts: vec![name("exeter")],
            names: vec!["example.org".into()],
            access: vec![Access::Public],
            settings: [("greeting".into(), "hello".into())].into(),
            secrets: vec!["token".into()],
        };
        assert_eq!(manifest.components, BTreeMap::from([(name("site"), site)]));
    }

    #[test]
    fn component_toml_parses_to_what_it_states() {
        let uses = |uses: &[Use]| uses.iter().copied().collect::<BTreeSet<Use>>();
        let grants = Grants {
            filesystem: [("/var/lib/site".into(), Mode::Read)].into(),
            state: true,
            sockets: Sockets {
                listen: vec![8080],
                loopback: vec![5000],
                connect: vec!["127.0.0.1:5432".into()],
            },
            http: vec!["api.example.org".into()],
            proc: vec!["git".into()],
            key: true,
            topics: [
                ("verify:proof".into(), uses(&[Use::Read, Use::Watch])),
                ("verify:request".into(), uses(&[Use::Produce])),
            ]
            .into(),
            containers: [("verify:proofs".into(), Mode::Read)].into(),
        };
        let requirements = Requirements {
            memory: 64 << 20,
            grants,
            topics: [("verify:request".into(), Keep::Period(THIRTY_DAYS))].into(),
        };
        assert_eq!(Requirements::parse(COMPONENT), Ok(requirements));
    }

    #[test]
    fn access_is_public_an_address_or_a_domain() {
        let text = "name = \"home\"\nstores = []\n[components.a]\nhosts = []\n\
                    access = [\"public\", \"alice@example.org\", \"@example.com\"]";
        let manifest = Manifest::parse(text).expect("the locket's file");
        let access = [
            Access::Public,
            Access::Address("alice@example.org".into()),
            Access::Domain("example.com".into()),
        ];
        assert_eq!(manifest.components[&name("a")].access, access);
    }

    #[test]
    fn a_key_the_file_does_not_know_is_refused_with_its_path() {
        let host = Manifest::parse(
            "name = \"home\"\n[hosts.exeter]\nplatform = \"aarch64-linux\"\nsize = 1",
        );
        let grant = Requirements::parse("memory = \"1 MiB\"\n[grants]\ndisk = 1");
        for (refused, key) in [
            (host.map(drop), "hosts.exeter"),
            (grant.map(drop), "grants"),
        ] {
            match refused {
                Err(Error::Value { key: path, message }) => assert!(
                    path.starts_with(key) && message.starts_with("unknown field `"),
                    "{path}: {message}"
                ),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_refused_value_is_reported_with_its_key() {
        let keep = Requirements::parse("memory = \"1 MiB\"\n[topics.visit]\nkeep = \"often\"");
        let expected = "expected `every`, `newest` or a period, as `30 days`, found `often`";
        assert_eq!(
            keep,
            Err(Error::Value {
                key: "topics.visit.keep".into(),
                message: expected.into()
            })
        );
        let unnamed = Manifest::parse("[hosts]");
        let message = "missing field `name`".into();
        assert_eq!(
            unnamed,
            Err(Error::Value {
                key: Manifest::FILE.into(),
                message
            })
        );
    }

    #[test]
    fn the_declaration_holds_what_the_files_state_and_locket_s_own_topics() {
        let declared =
            declare(&manifest(), &stated(), &sealed(), &built()).expect("the declaration");
        assert_eq!(declared.locket, "home");
        assert_eq!(declared.serial, 1);
        assert_eq!(declared.issuer, None);
        let laptop = declaration::Host {
            id: [2; 32],
            platform: Platform::Aarch64Darwin,
            system: None,
            machine: None,
        };
        assert_eq!(declared.hosts["laptop"], laptop);
        assert_eq!(declared.hosts["exeter"].id, [1; 32]);
        assert_eq!(declared.hosts["exeter"].system, Some(system()));
        assert_eq!(declared.stores, ["exeter"]);
        let log = &declared.components[native::LOG];
        assert_eq!((&log.source, &log.world), (&Source::Native, &native::log()));
        assert_eq!(log.hosts, ["exeter", "laptop"]);
        assert_eq!(
            declared.components[native::LOCKET].hosts,
            Vec::<String>::new()
        );
        let site = &declared.components["site"];
        assert_eq!(site.source, Source::Blob(SITE_BLOB));
        assert_eq!(site.hosts, ["exeter"]);
        assert_eq!(site.memory, 64 << 20);
        let settings = BTreeMap::from([
            ("greeting".to_owned(), Setting::Value("hello".into())),
            (
                "token".to_owned(),
                Setting::Sealed(BTreeMap::from([("exeter".to_owned(), vec![7])])),
            ),
        ]);
        assert_eq!(site.settings, settings);
        let topics: BTreeMap<String, Keep> = locket::keep()
            .into_iter()
            .map(|(topic, keep)| (topic.to_owned(), keep))
            .chain([("site:visit@1".to_owned(), Keep::Period(THIRTY_DAYS))])
            .collect();
        assert_eq!(declared.topics, topics);
    }

    #[test]
    fn a_component_with_no_world_or_requirements_is_refused() {
        let unstated = Error::Unstated("site".into());
        assert_eq!(
            refusal(&manifest(), &BTreeMap::new(), &sealed(), &built()),
            unstated
        );
    }

    #[test]
    fn a_locket_with_no_store_host_is_refused() {
        let mut manifest = manifest();
        manifest.stores.clear();
        assert_eq!(
            refusal(&manifest, &stated(), &sealed(), &built()),
            Error::NoStores
        );
        manifest.stores.push(name("bath"));
        let unknown = Error::Problem(Problem::UnknownStore("bath".into()));
        assert_eq!(refusal(&manifest, &stated(), &sealed(), &built()), unknown);
    }

    #[test]
    fn a_native_component_the_files_place_is_refused() {
        let mut manifest = manifest();
        let site = manifest.components[&name("site")].clone();
        manifest.components.insert(name(native::LOG), site);
        let native = Error::Native(native::LOG.into());
        assert_eq!(refusal(&manifest, &stated(), &sealed(), &built()), native);
        assert_eq!(Build::of(&manifest, &stated()), Err(native));
    }

    #[test]
    fn the_command_s_component_runs_where_a_component_exports_deploy() {
        let mut components = stated();
        components
            .get_mut("site")
            .expect("site")
            .world
            .exports
            .push(DEPLOY.into());
        let declared =
            declare(&manifest(), &components, &sealed(), &built()).expect("the declaration");
        assert_eq!(declared.components[native::LOCKET].hosts, ["exeter"]);
    }

    #[test]
    fn a_host_the_locket_does_not_state_is_refused() {
        let mut manifest = manifest();
        let site = manifest.components.get_mut(&name("site")).expect("site");
        site.hosts.push(name("bath"));
        site.secrets.clear();
        let problem = Problem::UnknownHost {
            component: "site".into(),
            host: "bath".into(),
        };
        assert_eq!(
            refusal(&manifest, &stated(), &sealed(), &built()),
            Error::Problem(problem)
        );
    }

    #[test]
    fn a_topic_granted_that_no_component_and_not_locket_states_is_refused() {
        let mut components = stated();
        let site = &mut components
            .get_mut("site")
            .expect("site")
            .requirements
            .grants;
        site.topics
            .insert("site:other@1".into(), [Use::Read].into());
        let problem = Problem::UnknownTopic {
            component: "site".into(),
            topic: "site:other@1".into(),
        };
        assert_eq!(
            refusal(&manifest(), &components, &sealed(), &built()),
            Error::Problem(problem)
        );
    }

    #[test]
    fn a_topic_stated_twice_is_refused() {
        let (mut files, mut components, mut building) = (manifest(), stated(), built());
        notes(&mut files, &mut components, &mut building);
        let topics = &mut components
            .get_mut("notes")
            .expect("notes")
            .requirements
            .topics;
        topics.insert("site:visit@1".into(), Keep::Newest);
        let twice = Error::StatedTwice("site:visit@1".into());
        assert_eq!(refusal(&files, &components, &sealed(), &building), twice);
        let (own, keep) = locket::keep()[0];
        let mut components = stated();
        let site = &mut components
            .get_mut("site")
            .expect("site")
            .requirements
            .topics;
        site.insert(own.into(), keep);
        let twice = Error::StatedTwice(own.into());
        assert_eq!(
            refusal(&manifest(), &components, &sealed(), &built()),
            twice
        );
    }

    #[test]
    fn a_name_two_components_serve_is_refused() {
        let (mut manifest, mut components, mut built) = (manifest(), stated(), built());
        notes(&mut manifest, &mut components, &mut built);
        let notes = manifest.components.get_mut(&name("notes")).expect("notes");
        notes.names.push("example.org".into());
        let problem = Problem::NamedTwice("example.org".into());
        assert_eq!(
            refusal(&manifest, &components, &sealed(), &built),
            Error::Problem(problem)
        );
    }

    #[test]
    fn a_secret_not_sealed_to_each_host_of_its_component_is_refused() {
        let unsealed = Error::Unsealed {
            component: "site".into(),
            secret: "token".into(),
            host: "exeter".into(),
        };
        assert_eq!(
            refusal(&manifest(), &stated(), &Sealed::new(), &built()),
            unsealed
        );
    }

    #[test]
    fn a_secret_that_is_also_a_setting_is_refused() {
        let mut manifest = manifest();
        let site = manifest.components.get_mut(&name("site")).expect("site");
        site.settings.insert("token".into(), "plain".into());
        let both = Error::SettingAndSecret {
            component: "site".into(),
            setting: "token".into(),
        };
        assert_eq!(refusal(&manifest, &stated(), &sealed(), &built()), both);
    }

    #[test]
    fn a_setting_or_secret_the_kernel_sets_is_refused() {
        let mut files = manifest();
        let site = files.components.get_mut(&name("site")).expect("site");
        site.settings.insert(setting::HOST.into(), "exeter".into());
        let reserved = Error::Reserved {
            component: "site".into(),
            setting: setting::HOST.into(),
        };
        assert_eq!(refusal(&files, &stated(), &sealed(), &built()), reserved);
        let mut files = manifest();
        let site = files.components.get_mut(&name("site")).expect("site");
        site.secrets.push(setting::KEY.into());
        let mut secrets = sealed();
        let key = BTreeMap::from([("exeter".to_owned(), vec![8])]);
        secrets.insert(("site".into(), setting::KEY.into()), key);
        let reserved = Error::Reserved {
            component: "site".into(),
            setting: setting::KEY.into(),
        };
        assert_eq!(refusal(&files, &stated(), &secrets, &built()), reserved);
        let mut files = manifest();
        let site = files.components.get_mut(&name("site")).expect("site");
        site.settings
            .insert(setting::DIRECTORY.into(), "/locket".into());
        let reserved = Error::Reserved {
            component: "site".into(),
            setting: setting::DIRECTORY.into(),
        };
        assert_eq!(refusal(&files, &stated(), &sealed(), &built()), reserved);
    }

    #[test]
    fn a_host_with_no_key_is_refused() {
        let mut lacking = built();
        lacking.hosts.remove("laptop");
        let unkeyed = Error::Unkeyed("laptop".into());
        assert_eq!(
            refusal(&manifest(), &stated(), &sealed(), &lacking),
            unkeyed
        );
    }

    #[test]
    fn a_host_whose_system_is_not_built_runs_its_image_and_a_component_not_built_is_left_out() {
        let mut lacking = built();
        lacking.systems.clear();
        lacking.sources.clear();
        let declared =
            declare(&manifest(), &stated(), &sealed(), &lacking).expect("the declaration");
        assert_eq!(declared.hosts["exeter"].system, None);
        assert!(!declared.components.contains_key("site"));
        assert!(declared.topics.contains_key("site:visit@1"));
    }

    #[test]
    fn a_grant_of_a_setting_s_directory_is_the_directory_it_holds() {
        let text = "memory = \"1 MiB\"\n[grants]\nfilesystem = { \"uploads\" = \"write\", \"images\" = \"read\" }";
        let mut components = stated();
        components.get_mut("site").expect("site").requirements =
            Requirements::parse(text).expect("a component's file");
        let mut files = manifest();
        let site = files.components.get_mut(&name("site")).expect("site");
        site.settings
            .insert("uploads".into(), "/var/lib/uploads".into());
        let mut given = built();
        given
            .settings
            .insert(setting::IMAGES.into(), "/images".into());
        let declared = declare(&files, &components, &sealed(), &given).expect("the declaration");
        let site = &declared.components["site"];
        let granted: Vec<&str> = site.grants.filesystem.keys().map(String::as_str).collect();
        assert_eq!(granted, ["/images", "/var/lib/uploads"]);
        assert_eq!(
            site.settings[setting::IMAGES],
            Setting::Value("/images".into())
        );
        given.settings.clear();
        let unset = Error::Unset {
            component: "site".into(),
            setting: setting::IMAGES.into(),
        };
        assert_eq!(refusal(&files, &components, &sealed(), &given), unset);
    }

    #[test]
    fn the_issuer_is_a_component_of_the_locket_with_the_keys_built() {
        let mut manifest = manifest();
        manifest.issuer = Some(name("site"));
        let declared = declare(&manifest, &stated(), &sealed(), &built()).expect("the declaration");
        let issuer = Issuer {
            component: "site".into(),
            keys: vec![[3; 32]],
        };
        assert_eq!(declared.issuer, Some(issuer));
        manifest.issuer = Some(name("authentication"));
        let unknown = Error::UnknownIssuer("authentication".into());
        assert_eq!(refusal(&manifest, &stated(), &sealed(), &built()), unknown);
    }

    #[test]
    fn a_build_is_each_system_each_webassembly_source_and_the_names_at_the_edge() {
        let mut components = stated();
        components
            .get_mut("site")
            .expect("site")
            .world
            .imports
            .push(HTTP_HANDLER.into());
        let build = Build {
            systems: BTreeMap::from([(
                "exeter".to_owned(),
                vec!["base".into(), "mail-server".into()],
            )]),
            sources: BTreeMap::from([("site".to_owned(), Some("site".into()))]),
            names: vec!["example.org".into()],
            edge: vec!["exeter".into()],
        };
        assert_eq!(Build::of(&manifest(), &components), Ok(build));
        let no_edge = Build::of(&manifest(), &stated()).expect("the build");
        assert_eq!(no_edge.edge, Vec::<String>::new());
    }

    #[test]
    fn what_a_person_reads_of_a_refusal() {
        let platform = "name = \"home\"\n[hosts.exeter]\nplatform = \"arm\"";
        let errors = [
            Error::Syntax {
                line: 2,
                message: "invalid table header".into(),
            },
            Manifest::parse(platform).expect_err("a refusal"),
            Error::NoStores,
            Error::Native("log".into()),
            Error::Unstated("site".into()),
            Error::StatedTwice("site:visit@1".into()),
            Error::SettingAndSecret {
                component: "site".into(),
                setting: "token".into(),
            },
            Error::Reserved {
                component: "site".into(),
                setting: "host".into(),
            },
            Error::Unsealed {
                component: "site".into(),
                secret: "token".into(),
                host: "exeter".into(),
            },
            Error::Unkeyed("laptop".into()),
            Error::Unset {
                component: "hypervisor".into(),
                setting: "guests".into(),
            },
            Error::UnknownIssuer("authentication".into()),
            Error::Problem(Problem::UnknownHost {
                component: "log".into(),
                host: "bath".into(),
            }),
        ];
        let read: String = errors.iter().map(|error| format!("{error}\n")).collect();
        expect![[r#"
            invalid TOML at line 2: invalid table header
            invalid `hosts.exeter.platform`: expected `aarch64-linux`, `x86_64-linux` or `aarch64-darwin`, found `arm`
            no store host is stated
            `log` is a native component, which the files do not place
            `site` states no world or requirements
            the topic `site:visit@1` is stated twice
            `site` states `token` as a setting and as a secret
            `site` states `host`, which locket sets
            `site`'s secret `token` is not sealed to `exeter`
            `laptop` has no key
            `hypervisor` is granted the directory of `guests`, which is not set
            the issuer `authentication` is no component
            `log` runs on `bath`, which is no host
        "#]]
        .assert_eq(&read);
    }
}
