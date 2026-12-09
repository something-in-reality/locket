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
//! relay = "https://relay.example.org"  # optional: the relay every host's endpoint uses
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
//! hosts = ["exeter", "laptop"]
//! names = ["example.org"]
//! access = ["public"]             # `public`, an address, or `@` and a domain
//! settings = { greeting = "hello" }
//! secrets = ["token", { name = "key", hosts = ["exeter"] }]  # sealed in the locket's files
//! derived = ["password"]          # derived from the key, sealed as a secret is
//! ```
//!
//! A secret is sealed to each host of its component, or to the hosts it states. A machine's
//! settings are strings, and a table among them states its keys as TOML's dotted keys do:
//! `snapshots = { every = "1d" }` is the setting `snapshots.every`.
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
//! sockets = { listen = [8080], loopback = ["port"], connect = ["127.0.0.1:5432"] }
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
//! ([`locket::setting::is_commands`]). A port of `sockets`' `listen` and `loopback` is a number,
//! or the name of a setting of `locket.toml` that holds one ([`Port`]), so a port is stated once,
//! where the component is placed.
//!
//! Each word of the files is the contract's type, read through its `FromStr`. A host's `modules`
//! name directories of the locket's `modules/`; a host with none is one locket does not switch. A
//! key either file does not know is refused, and a refusal names its key.
//! The files place no native component: [`declare`] places each on every host, and the command's
//! own on the hosts of the component that exports `locket:deploy/deploy`.
//! [`Build::of`] returns what a deploy builds and shows first; [`declare`] joins the two files
//! with each component's world and what exists.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use bytesize::ByteSize;
use iroh_base::RelayUrl;
use locket::blob::Object;
use locket::declaration::{
    self, Access, Declaration, Grants, HostId, Issuer, Machine, Platform, Problem, Setting,
    Sockets, Source, World,
};
use locket::interface::{DEPLOY, HTTP_HANDLER};
use locket::{Keep, Name, Topic, native, nix, setting};
use serde::Deserialize;
use serde::de::{self, DeserializeOwned, Deserializer};
use serde_with::{DisplayFromStr, serde_as};

/// A locket's `locket.toml`: where things run.
#[serde_as]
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
    /// The relay every host's endpoint uses, carried in each credential the command derives;
    /// `None` for iroh's default relays.
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[serde(default)]
    pub relay: Option<RelayUrl>,
    /// Each host, by name.
    #[serde(default)]
    pub hosts: BTreeMap<Name, Host>,
    /// Each WebAssembly component the locket places, by name.
    #[serde(default)]
    pub components: BTreeMap<Name, Component>,
}

/// A host as `locket.toml` states it.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// What it runs on.
    #[serde_as(as = "DisplayFromStr")]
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
#[serde_as]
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
    #[serde_as(as = "Vec<DisplayFromStr>")]
    #[serde(default)]
    pub access: Vec<Access>,
    /// Its settings, each a value.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// Its secrets: settings sealed in the locket's files, each sealed to the hosts it reaches.
    #[serde(default)]
    pub secrets: Vec<Secret>,
    /// Its derived secrets: settings the `locket` command derives from the key by the
    /// component's name and the secret's, each sealed to the hosts it reaches.
    #[serde(default)]
    pub derived: Vec<Secret>,
}

/// A secret of a component: the setting it is, and the hosts it is sealed to.
///
/// `locket.toml` states it as its name, `"token"`, sealed to each host of its component, or as a
/// table, `{ name = "token", hosts = ["exeter"] }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Secret {
    /// The setting's name.
    pub name: String,
    /// The hosts it is sealed to; `None` for each host of its component.
    pub hosts: Option<Vec<Name>>,
}

impl From<&str> for Secret {
    /// Returns the secret `name`, sealed to each host of its component.
    fn from(name: &str) -> Secret {
        Secret {
            name: name.to_owned(),
            hosts: None,
        }
    }
}

impl<'de> Deserialize<'de> for Secret {
    /// Reads a secret as its name, or as a table of its name and hosts.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Secret, D::Error> {
        /// A secret as a table states it.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Stated {
            name: String,
            hosts: Vec<Name>,
        }

        /// Reads a secret's name or its table.
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Secret;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a secret's name, or a table of its `name` and `hosts`")
            }

            fn visit_str<E: de::Error>(self, name: &str) -> Result<Secret, E> {
                Ok(Secret::from(name))
            }

            fn visit_map<M: de::MapAccess<'de>>(self, map: M) -> Result<Secret, M::Error> {
                let Stated { name, hosts } =
                    Stated::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(Secret {
                    name,
                    hosts: Some(hosts),
                })
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// A component's `component.toml`: what it requires.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    /// The most memory an instance of it holds, in bytes, stated as a size: `64 MiB`.
    #[serde(deserialize_with = "memory")]
    pub memory: u64,
    /// What its imports reach, as the file states it: [`Requirements::grants`] resolves the
    /// settings it names.
    #[serde(default)]
    pub grants: Grants<Port>,
    /// Each topic it produces, and what the topic keeps.
    #[serde(default, deserialize_with = "topics")]
    pub topics: BTreeMap<Topic, Keep>,
}

/// A port of a `sockets` grant as `component.toml` states it: a number, or the name of a setting
/// that holds one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Port {
    /// The port.
    Number(u16),
    /// The setting that holds the port.
    Setting(String),
}

impl<'de> Deserialize<'de> for Port {
    /// Reads a port as its number, or as the name of its setting.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Port, D::Error> {
        /// Reads a port's number or its setting's name.
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = Port;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a port, or the name of a setting that holds one")
            }

            fn visit_i64<E: de::Error>(self, port: i64) -> Result<Port, E> {
                let port = u16::try_from(port)
                    .map_err(|_| E::custom(format!("expected a port, found {port}")))?;
                Ok(Port::Number(port))
            }

            fn visit_u64<E: de::Error>(self, port: u64) -> Result<Port, E> {
                let port = u16::try_from(port)
                    .map_err(|_| E::custom(format!("expected a port, found {port}")))?;
                Ok(Port::Number(port))
            }

            fn visit_str<E: de::Error>(self, setting: &str) -> Result<Port, E> {
                Ok(Port::Setting(setting.to_owned()))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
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
pub type Sealed = BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>>;

/// What a deploy builds before it declares, and the names it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// Each host with modules, by name, and its modules: the systems to build.
    pub systems: BTreeMap<Name, Vec<String>>,
    /// Each WebAssembly component, by name, and the input of the locket's flake that builds it:
    /// `None` for a component of locket's release.
    pub sources: BTreeMap<Name, Option<String>>,
    /// Each DNS name a component serves.
    pub names: Vec<String>,
    /// The hosts every name points at: those of the components whose world imports
    /// `wasi:http/handler`.
    pub edge: Vec<Name>,
}

/// What exists beside the files: what the command derives, and what is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    /// One more than the declaration this replaces.
    pub serial: u64,
    /// Each host's id, which the command derives.
    pub hosts: BTreeMap<Name, HostId>,
    /// The system each host runs, by its name; a host it lacks runs its image as it is.
    pub systems: BTreeMap<Name, nix::StorePath>,
    /// The WebAssembly of each component that exists: each of the release, and each built.
    pub sources: BTreeMap<Name, Object>,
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
    Native(Name),
    /// A component of `locket.toml` has no world or requirements.
    #[error("`{0}` states no world or requirements")]
    Unstated(Name),
    /// A topic is stated twice: by two components, or by a component and locket itself.
    #[error("the topic `{0}` is stated twice")]
    StatedTwice(Topic),
    /// A component states one setting twice: as two of a value, a secret and a derived secret,
    /// or as one of them twice.
    #[error("`{component}` states the setting `{setting}` twice")]
    SettingTwice {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
    },
    /// A component's secret is sealed to a host it does not run on.
    #[error("`{component}`'s secret `{secret}` is sealed to `{host}`, which it does not run on")]
    Unplaced {
        /// The component.
        component: Name,
        /// The secret.
        secret: String,
        /// The host.
        host: Name,
    },
    /// A component states, as a setting or a secret, a setting the kernel or the `locket` command
    /// gives ([`locket::setting`]).
    #[error("`{component}` states `{setting}`, which locket sets")]
    Reserved {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
    },
    /// A component's secret is not sealed to a host it runs on.
    #[error("`{component}`'s secret `{secret}` is not sealed to `{host}`")]
    Unsealed {
        /// The component.
        component: Name,
        /// The secret.
        secret: String,
        /// The host.
        host: Name,
    },
    /// A host has no key in what exists.
    #[error("`{0}` has no key")]
    Unkeyed(Name),
    /// A component's grant names a setting that holds no value: one not set, or sealed.
    #[error("`{component}`'s grant names `{setting}`, which is not set")]
    Unset {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
    },
    /// A component's `sockets` grant names a setting that holds no port.
    #[error("`{component}`'s grant names `{setting}`, which holds `{value}`, not a port")]
    Port {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
        /// What it holds.
        value: String,
    },
    /// The issuer is no component of `locket.toml`.
    #[error("the issuer `{0}` is no component")]
    UnknownIssuer(Name),
    /// The declaration has a problem that does not depend on the native components the command
    /// adds.
    #[error(transparent)]
    Problem(Problem),
}

impl Manifest {
    /// The file's name in a locket's directory.
    pub const FILE: &'static str = "locket.toml";
}

impl FromStr for Manifest {
    type Err = Error;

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
    /// let manifest: Manifest =
    ///     "name = \"home\"\nstores = [\"exeter\"]\n[hosts.exeter]\nplatform = \"aarch64-linux\"\n"
    ///         .parse()?;
    /// assert_eq!(manifest.name, "home");
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    fn from_str(text: &str) -> Result<Manifest, Error> {
        parse(text, Manifest::FILE)
    }
}

impl Requirements {
    /// The file's name beside a component's `world.wit`.
    pub const FILE: &'static str = "component.toml";

    /// Returns the grants of the component `component`, whose settings are `settings`: each
    /// `filesystem` grant that names a setting in place of a path granted the directory the
    /// setting holds, and each port of [`sockets`](Requirements::sockets) the port it states.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unset`] for a setting a grant names that `settings` lacks, and
    /// [`Error::Port`] for a port's setting that holds no port.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::BTreeMap;
    ///
    /// use locket::Name;
    /// use locket_manifest::Requirements;
    ///
    /// let requirements: Requirements =
    ///     "memory = \"1 MiB\"\n[grants]\nfilesystem = { \"guests\" = \"write\" }\n".parse()?;
    /// let settings = BTreeMap::from([("guests".to_owned(), "/var/lib/guests".to_owned())]);
    /// let grants = requirements.grants(&Name::from_static("hypervisor"), &settings)?;
    /// assert!(grants.filesystem.contains_key("/var/lib/guests"));
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    pub fn grants(
        &self,
        component: &Name,
        settings: &BTreeMap<String, String>,
    ) -> Result<Grants, Error> {
        let mut filesystem = BTreeMap::new();
        for (path, &mode) in &self.grants.filesystem {
            let path = if path.starts_with('/') {
                path.clone()
            } else {
                setting(component, settings, path)?.to_owned()
            };
            filesystem.insert(path, mode);
        }
        let grants = &self.grants;
        Ok(Grants {
            filesystem,
            state: grants.state,
            sockets: self.sockets(component, settings)?,
            http: grants.http.clone(),
            proc: grants.proc.clone(),
            key: grants.key,
            topics: grants.topics.clone(),
            containers: grants.containers.clone(),
        })
    }

    /// Returns what the `sockets` grant of the component `component`, whose settings are
    /// `settings`, reaches: each port as it states it, or as the setting it names holds it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unset`] for a setting a port names that `settings` lacks, and
    /// [`Error::Port`] for one that holds no port.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::BTreeMap;
    ///
    /// use locket::Name;
    /// use locket_manifest::Requirements;
    ///
    /// let requirements: Requirements =
    ///     "memory = \"1 MiB\"\n[grants]\nsockets = { loopback = [\"port\"] }\n".parse()?;
    /// let settings = BTreeMap::from([("port".to_owned(), "5001".to_owned())]);
    /// let sockets = requirements.sockets(&Name::from_static("nix-cache"), &settings)?;
    /// assert_eq!(sockets.loopback, [5001]);
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    pub fn sockets(
        &self,
        component: &Name,
        settings: &BTreeMap<String, String>,
    ) -> Result<Sockets, Error> {
        let ports = |ports: &[Port]| -> Result<Vec<u16>, Error> {
            let port = |port: &Port| match port {
                Port::Number(port) => Ok(*port),
                Port::Setting(name) => {
                    let value = setting(component, settings, name)?;
                    value.parse().map_err(|_| Error::Port {
                        component: component.clone(),
                        setting: name.clone(),
                        value: value.to_owned(),
                    })
                }
            };
            ports.iter().map(port).collect()
        };
        let stated = &self.grants.sockets;
        Ok(Sockets {
            listen: ports(&stated.listen)?,
            loopback: ports(&stated.loopback)?,
            connect: stated.connect.clone(),
        })
    }

    /// Returns the settings the `locket` command gives that the grants name.
    fn commands(&self) -> impl Iterator<Item = &str> {
        let named = self.grants.filesystem.keys().map(String::as_str);
        named.filter(|&setting| setting::is_commands(setting))
    }
}

impl FromStr for Requirements {
    type Err = Error;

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
    /// let requirements: Requirements = "memory = \"64 MiB\"\n[grants]\nproc = [\"git\"]\n".parse()?;
    /// assert_eq!(requirements.memory, 64 << 20);
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    fn from_str(text: &str) -> Result<Requirements, Error> {
        parse(text, Requirements::FILE)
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
    pub fn of(manifest: &Manifest, components: &BTreeMap<Name, Stated>) -> Result<Build, Error> {
        let mut edge = Vec::new();
        for (name, component) in &manifest.components {
            let world = &stated(components, name)?.world;
            if world.imports.iter().any(|import| import == HTTP_HANDLER) {
                edge.extend(component.hosts.iter().cloned());
            }
        }
        edge.sort_unstable();
        edge.dedup();
        Ok(Build {
            systems: manifest
                .hosts
                .iter()
                .filter_map(|(name, host)| Some((name.clone(), host.modules.clone()?)))
                .collect(),
            sources: manifest
                .components
                .iter()
                .map(|(name, component)| (name.clone(), component.source.clone()))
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
/// [`Error::StatedTwice`] for a topic stated twice, [`Error::SettingTwice`] for a setting a
/// component states twice, [`Error::Unplaced`] and [`Error::Unsealed`] for a secret sealed to a
/// host its component does not run on or not sealed to a host it reaches, [`Error::Reserved`]
/// for a setting or secret locket sets, [`Error::Unset`] for a
/// grant of a setting's directory that is not set, [`Error::Unkeyed`] for a host `built` has no
/// key of, [`Error::UnknownIssuer`] for an issuer that is no component, and [`Error::Problem`]
/// for the first of the declaration's [`problems`](Declaration::problems).
pub fn declare(
    manifest: &Manifest,
    components: &BTreeMap<Name, Stated>,
    sealed: &Sealed,
    built: &Built,
) -> Result<Declaration, Error> {
    if manifest.stores.is_empty() {
        return Err(Error::NoStores);
    }
    let mut topics: BTreeMap<Topic, Keep> = locket::keep().into_iter().collect();
    let mut placed = BTreeMap::new();
    for (name, component) in &manifest.components {
        let stated = stated(components, name)?;
        for (topic, &keep) in &stated.requirements.topics {
            if topics.insert(topic.clone(), keep).is_some() {
                return Err(Error::StatedTwice(topic.clone()));
            }
        }
        let declared = component.declare(name, stated, sealed, built)?;
        if let Some(&source) = built.sources.get(name) {
            let source = Source::Blob(source);
            placed.insert(name.clone(), declaration::Component { source, ..declared });
        }
    }
    let mut deploys: Vec<Name> = placed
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
    let every: Vec<Name> = manifest.hosts.keys().cloned().collect();
    let containers: BTreeSet<Topic> = placed
        .values()
        .flat_map(|component| component.grants.containers.keys().cloned())
        .collect();
    for (name, world, grants) in native::components(&containers) {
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
        placed.insert(name, component);
    }
    let mut hosts = BTreeMap::new();
    for (name, host) in &manifest.hosts {
        hosts.insert(name.clone(), host.declare(name, built)?);
    }
    let issuer = match &manifest.issuer {
        None => None,
        Some(component) if manifest.components.contains_key(component) => Some(Issuer {
            component: component.clone(),
            keys: built.issuer.clone(),
        }),
        Some(component) => return Err(Error::UnknownIssuer(component.clone())),
    };
    let declared = Declaration {
        locket: manifest.name.clone(),
        serial: built.serial,
        hosts,
        stores: manifest.stores.clone(),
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
fn stated<'a>(components: &'a BTreeMap<Name, Stated>, name: &Name) -> Result<&'a Stated, Error> {
    if native::components([])
        .iter()
        .any(|(native, ..)| native == name)
    {
        return Err(Error::Native(name.clone()));
    }
    components
        .get(name)
        .ok_or_else(|| Error::Unstated(name.clone()))
}

impl Host {
    /// Returns the host `name` as the declaration states it, with its key and the system it
    /// runs.
    fn declare(&self, name: &Name, built: &Built) -> Result<declaration::Host, Error> {
        let id = *built
            .hosts
            .get(name)
            .ok_or_else(|| Error::Unkeyed(name.clone()))?;
        Ok(declaration::Host {
            id,
            platform: self.platform,
            system: built.systems.get(name).cloned(),
            machine: self.machine.clone(),
        })
    }
}

impl Component {
    /// Returns the hosts `secret`, a secret of this component, is sealed to: those it states, or
    /// else each host the component runs on.
    pub fn sealed_to<'a>(&'a self, secret: &'a Secret) -> &'a [Name] {
        secret.hosts.as_deref().unwrap_or(&self.hosts)
    }

    /// Returns the component `name` as the declaration states it, with what its source states,
    /// each secret and derived secret sealed to the hosts it reaches, and each setting of the
    /// `locket` command its grants name; its source is native until its WebAssembly is set.
    fn declare(
        &self,
        name: &Name,
        stated: &Stated,
        sealed: &Sealed,
        built: &Built,
    ) -> Result<declaration::Component, Error> {
        let mut settings: BTreeMap<String, Setting> = self
            .settings
            .iter()
            .map(|(setting, value)| (setting.clone(), Setting::Value(value.clone())))
            .collect();
        for secret in self.secrets.iter().chain(&self.derived) {
            let sealings = sealed.get(&(name.clone(), secret.name.clone()));
            let mut to = BTreeMap::new();
            for host in self.sealed_to(secret) {
                if !self.hosts.contains(host) {
                    return Err(Error::Unplaced {
                        component: name.clone(),
                        secret: secret.name.clone(),
                        host: host.clone(),
                    });
                }
                let bytes = sealings
                    .and_then(|sealings| sealings.get(host))
                    .ok_or_else(|| Error::Unsealed {
                        component: name.clone(),
                        secret: secret.name.clone(),
                        host: host.clone(),
                    })?;
                to.insert(host.clone(), bytes.clone());
            }
            if settings
                .insert(secret.name.clone(), Setting::Sealed(to))
                .is_some()
            {
                return Err(Error::SettingTwice {
                    component: name.clone(),
                    setting: secret.name.clone(),
                });
            }
        }
        let reserved =
            |setting: &&String| setting::is_kernels(setting) || setting::is_commands(setting);
        if let Some(setting) = settings.keys().find(reserved) {
            return Err(Error::Reserved {
                component: name.clone(),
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
            hosts: self.hosts.clone(),
            names: self.names.clone(),
            access: self.access.clone(),
            settings,
            grants: stated.requirements.grants(name, &values)?,
            memory: stated.requirements.memory,
        })
    }
}

/// Returns the value of the setting `name` of the component `component`, whose settings are
/// `settings`, which a grant names.
fn setting<'a>(
    component: &Name,
    settings: &'a BTreeMap<String, String>,
    name: &str,
) -> Result<&'a str, Error> {
    let value = settings.get(name).ok_or_else(|| Error::Unset {
        component: component.clone(),
        setting: name.to_owned(),
    });
    value.map(String::as_str)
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

/// Reads a component's `memory`: a size, in bytes.
fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    let size = text
        .parse::<ByteSize>()
        .map_err(|_| de::Error::custom(format!("expected a size, as `64 MiB`, found `{text}`")))?;
    Ok(size.as_u64())
}

/// Reads a host's `machine`: one provider, and its settings, each table among them read as its
/// dotted keys.
fn machine<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Machine>, D::Error> {
    let stated = BTreeMap::<Name, toml::Table>::deserialize(deserializer)?;
    let mut providers = stated.into_iter();
    let (Some((provider, table)), None) = (providers.next(), providers.next()) else {
        return Err(de::Error::custom("expected one provider and its settings"));
    };
    let mut settings = BTreeMap::new();
    dotted("", table, &mut settings).map_err(de::Error::custom)?;
    Ok(Some(Machine { provider, settings }))
}

/// Adds each string of `table` to `settings` by its dotted key below `prefix`.
fn dotted(
    prefix: &str,
    table: toml::Table,
    settings: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    for (key, value) in table {
        let key = format!("{prefix}{key}");
        match value {
            toml::Value::String(value) => {
                settings.insert(key, value);
            }
            toml::Value::Table(table) => dotted(&format!("{key}."), table, settings)?,
            other => {
                let kind = other.type_str();
                return Err(format!(
                    "expected `{key}` a string or a table, found {kind}"
                ));
            }
        }
    }
    Ok(())
}

/// Reads a component's `topics`: each topic it produces, and what the topic keeps.
fn topics<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<Topic, Keep>, D::Error> {
    /// A topic as the file states it.
    #[serde_as]
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Produced {
        #[serde_as(as = "DisplayFromStr")]
        keep: Keep,
    }

    let topics = BTreeMap::<Topic, Produced>::deserialize(deserializer)?;
    Ok(topics
        .into_iter()
        .map(|(topic, Produced { keep })| (topic, keep))
        .collect())
}

#[cfg(test)]
mod tests {

    use expect_test::expect;
    use iroh_base::SecretKey;
    use locket::declaration::{Mode, Sockets, Use};
    use locket::interface::{HTTP_HANDLER, KEYVALUE_STORE, KEYVALUE_WATCHER, MESSAGING_PRODUCER};

    use super::*;

    /// `locket.toml` as the design states it.
    const LOCKET: &str = r#"
        name = "home"
        stores = ["exeter"]
        relay = "https://relay.example.org"

        [hosts.exeter]
        platform = "aarch64-linux"
        modules = ["base", "mail-server"]

        [hosts.exeter.machine.google-cloud]
        zone = "australia-southeast1-b"
        type = "c4a-standard-1"
        snapshots = { every = "1d", keep = "14d" }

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
        sockets = { listen = [8080], loopback = ["port"], connect = ["127.0.0.1:5432"] }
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

    const VISIT: Topic = Topic::from_static("site:visit@1");

    const THIRTY_DAYS: u64 = 30 * 24 * 60 * 60;

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn topic(text: &str) -> Topic {
        text.parse().expect("a topic")
    }

    fn id(byte: u8) -> HostId {
        SecretKey::from_bytes(&[byte; 32]).public().into()
    }

    fn manifest() -> Manifest {
        LOCKET.parse().expect("the locket's file")
    }

    /// What `site` states: [`SITE`], and a world that sends to the log and watches.
    fn stated() -> BTreeMap<Name, Stated> {
        let world = World {
            imports: vec![KEYVALUE_STORE.into(), MESSAGING_PRODUCER.into()],
            exports: vec![HTTP_HANDLER.into(), KEYVALUE_WATCHER.into()],
        };
        let requirements = SITE.parse().expect("a component's file");
        BTreeMap::from([(
            name("site"),
            Stated {
                world,
                requirements,
            },
        )])
    }

    /// Adds `notes`, a WebAssembly component on `exeter` with an empty world, as stated and built.
    fn notes(manifest: &mut Manifest, components: &mut BTreeMap<Name, Stated>, built: &mut Built) {
        let notes = Component {
            source: Some("notes".into()),
            hosts: vec![name("exeter")],
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            secrets: Vec::new(),
            derived: Vec::new(),
        };
        manifest.components.insert(name("notes"), notes);
        let requirements = "memory = \"1 MiB\"".parse().expect("a component's file");
        components.insert(
            name("notes"),
            Stated {
                world: World::default(),
                requirements,
            },
        );
        built.sources.insert(name("notes"), SITE_BLOB);
    }

    /// `site`'s secret `token`, sealed to `exeter`.
    fn sealed() -> Sealed {
        let token = BTreeMap::from([(name("exeter"), vec![7])]);
        Sealed::from([((name("site"), "token".to_owned()), token)])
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
            hosts: BTreeMap::from([(name("exeter"), id(1)), (name("laptop"), id(2))]),
            systems: BTreeMap::from([(name("exeter"), system())]),
            sources: BTreeMap::from([(name("site"), SITE_BLOB)]),
            issuer: vec![[3; 32]],
            settings: BTreeMap::new(),
        }
    }

    fn system() -> nix::StorePath {
        nix::StorePath("/nix/store/00000000000000000000000000000000-system".into())
    }

    fn refusal(
        manifest: &Manifest,
        components: &BTreeMap<Name, Stated>,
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
        let relay = manifest.relay.as_ref().map(|relay| relay.as_str());
        assert_eq!(relay, Some("https://relay.example.org/"));
        let machine = Machine {
            provider: name("google-cloud"),
            settings: [
                ("zone".into(), "australia-southeast1-b".into()),
                ("type".into(), "c4a-standard-1".into()),
                ("snapshots.every".into(), "1d".into()),
                ("snapshots.keep".into(), "14d".into()),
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
            derived: Vec::new(),
        };
        assert_eq!(manifest.components, BTreeMap::from([(name("site"), site)]));
    }

    #[test]
    fn a_secret_is_its_name_or_a_table_of_its_name_and_hosts() {
        let text = "name = \"home\"\nstores = []\n[components.a]\nhosts = [\"exeter\", \"york\"]\n\
                    secrets = [\"token\", { name = \"key\", hosts = [\"exeter\"] }]\n\
                    derived = [\"password\"]";
        let manifest: Manifest = text.parse().expect("the locket's file");
        let a = &manifest.components[&name("a")];
        let key = Secret {
            name: "key".into(),
            hosts: Some(vec![name("exeter")]),
        };
        assert_eq!(a.secrets, [Secret::from("token"), key.clone()]);
        assert_eq!(a.derived, [Secret::from("password")]);
        assert_eq!(a.sealed_to(&a.secrets[0]), [name("exeter"), name("york")]);
        assert_eq!(a.sealed_to(&key), [name("exeter")]);
        let unknown = "name = \"home\"\nstores = []\n[components.a]\nhosts = []\n\
                       secrets = [{ name = \"key\", host = \"exeter\" }]";
        let refused = unknown.parse::<Manifest>();
        assert!(
            matches!(&refused, Err(Error::Value { key, .. }) if key.starts_with("components.a.secrets")),
            "{refused:?}"
        );
    }

    #[test]
    fn a_machine_setting_neither_a_string_nor_a_table_is_refused() {
        let text = "name = \"home\"\nstores = []\n[hosts.exeter]\nplatform = \"aarch64-linux\"\n\
                    machine = { google-cloud = { disk = 10 } }";
        let refused = text.parse::<Manifest>();
        assert!(
            matches!(&refused, Err(Error::Value { key, .. }) if key.starts_with("hosts.exeter")),
            "{refused:?}"
        );
    }

    #[test]
    fn component_toml_parses_to_what_it_states() {
        let uses = |uses: &[Use]| uses.iter().copied().collect::<BTreeSet<Use>>();
        let grants = Grants {
            filesystem: [("/var/lib/site".into(), Mode::Read)].into(),
            state: true,
            sockets: Sockets {
                listen: vec![Port::Number(8080)],
                loopback: vec![Port::Setting("port".into())],
                connect: vec!["127.0.0.1:5432".into()],
            },
            http: vec!["api.example.org".into()],
            proc: vec!["git".into()],
            key: true,
            topics: [
                (topic("verify:proof"), uses(&[Use::Read, Use::Watch])),
                (topic("verify:request"), uses(&[Use::Produce])),
            ]
            .into(),
            containers: [(topic("verify:proofs"), Mode::Read)].into(),
        };
        let requirements = Requirements {
            memory: 64 << 20,
            grants,
            topics: [(topic("verify:request"), Keep::Period(THIRTY_DAYS))].into(),
        };
        assert_eq!(COMPONENT.parse(), Ok(requirements));
    }

    #[test]
    fn access_is_public_an_address_or_a_domain() {
        let text = "name = \"home\"\nstores = []\n[components.a]\nhosts = []\n\
                    access = [\"public\", \"alice@example.org\", \"@example.com\"]";
        let manifest: Manifest = text.parse().expect("the locket's file");
        let access = [
            Access::Public,
            Access::Address("alice@example.org".into()),
            Access::Domain("example.com".into()),
        ];
        assert_eq!(manifest.components[&name("a")].access, access);
    }

    #[test]
    fn a_key_the_file_does_not_know_is_refused_with_its_path() {
        let host = "name = \"home\"\n[hosts.exeter]\nplatform = \"aarch64-linux\"\nsize = 1"
            .parse::<Manifest>();
        let grant = "memory = \"1 MiB\"\n[grants]\ndisk = 1".parse::<Requirements>();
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
        let keep =
            "memory = \"1 MiB\"\n[topics.\"a:visit\"]\nkeep = \"often\"".parse::<Requirements>();
        let expected = "expected `every`, `newest` or a period, as `30 days`, found `often`";
        assert_eq!(
            keep,
            Err(Error::Value {
                key: "topics.a:visit.keep".into(),
                message: expected.into()
            })
        );
        let unnamed = "[hosts]".parse::<Manifest>();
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
            id: id(2),
            platform: Platform::Aarch64Darwin,
            system: None,
            machine: None,
        };
        assert_eq!(declared.hosts["laptop"], laptop);
        assert_eq!(declared.hosts["exeter"].id, id(1));
        assert_eq!(declared.hosts["exeter"].system, Some(system()));
        assert_eq!(declared.stores, ["exeter"]);
        let log = &declared.components[native::LOG];
        assert_eq!((&log.source, &log.world), (&Source::Native, &native::log()));
        assert_eq!(log.hosts, ["exeter", "laptop"]);
        assert_eq!(
            declared.components[native::LOCKET].hosts,
            Vec::<Name>::new()
        );
        let site = &declared.components["site"];
        assert_eq!(site.source, Source::Blob(SITE_BLOB));
        assert_eq!(site.hosts, ["exeter"]);
        assert_eq!(site.memory, 64 << 20);
        let settings = BTreeMap::from([
            ("greeting".to_owned(), Setting::Value("hello".into())),
            (
                "token".to_owned(),
                Setting::Sealed(BTreeMap::from([(name("exeter"), vec![7])])),
            ),
        ]);
        assert_eq!(site.settings, settings);
        let topics: BTreeMap<Topic, Keep> = locket::keep()
            .into_iter()
            .chain([(VISIT, Keep::Period(THIRTY_DAYS))])
            .collect();
        assert_eq!(declared.topics, topics);
    }

    #[test]
    fn a_component_with_no_world_or_requirements_is_refused() {
        let unstated = Error::Unstated(name("site"));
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
        let unknown = Error::Problem(Problem::UnknownStore(name("bath")));
        assert_eq!(refusal(&manifest, &stated(), &sealed(), &built()), unknown);
    }

    #[test]
    fn a_native_component_the_files_place_is_refused() {
        let mut manifest = manifest();
        let site = manifest.components[&name("site")].clone();
        manifest.components.insert(name(native::LOG), site);
        let native = Error::Native(name(native::LOG));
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
        let site = manifest.components.get_mut("site").expect("site");
        site.hosts.push(name("bath"));
        site.secrets.clear();
        let problem = Problem::UnknownHost {
            component: name("site"),
            host: name("bath"),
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
            .insert(topic("site:other@1"), [Use::Read].into());
        let problem = Problem::UnknownTopic {
            component: name("site"),
            topic: topic("site:other@1"),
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
        topics.insert(VISIT, Keep::Newest);
        let twice = Error::StatedTwice(VISIT);
        assert_eq!(refusal(&files, &components, &sealed(), &building), twice);
        let [(own, keep), ..] = locket::keep();
        let mut components = stated();
        let site = &mut components
            .get_mut("site")
            .expect("site")
            .requirements
            .topics;
        site.insert(own.clone(), keep);
        let twice = Error::StatedTwice(own);
        assert_eq!(
            refusal(&manifest(), &components, &sealed(), &built()),
            twice
        );
    }

    #[test]
    fn a_name_two_components_serve_is_refused() {
        let (mut manifest, mut components, mut built) = (manifest(), stated(), built());
        notes(&mut manifest, &mut components, &mut built);
        let notes = manifest.components.get_mut("notes").expect("notes");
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
            component: name("site"),
            secret: "token".into(),
            host: name("exeter"),
        };
        assert_eq!(
            refusal(&manifest(), &stated(), &Sealed::new(), &built()),
            unsealed
        );
    }

    #[test]
    fn a_setting_stated_as_two_of_a_value_a_secret_and_a_derived_secret_is_refused() {
        let twice = Error::SettingTwice {
            component: name("site"),
            setting: "token".into(),
        };
        let mut valued = manifest();
        let site = valued.components.get_mut("site").expect("site");
        site.settings.insert("token".into(), "plain".into());
        assert_eq!(refusal(&valued, &stated(), &sealed(), &built()), twice);
        let mut derived = manifest();
        let site = derived.components.get_mut("site").expect("site");
        site.derived.push("token".into());
        assert_eq!(refusal(&derived, &stated(), &sealed(), &built()), twice);
    }

    // A secret that states its hosts is sealed to those alone, and to none its component does not
    // run on; a derived secret is sealed as a secret is.
    #[test]
    fn a_secret_is_sealed_to_the_hosts_it_states_of_its_component() {
        let mut files = manifest();
        let site = files.components.get_mut("site").expect("site");
        site.hosts.push(name("laptop"));
        site.secrets = vec![Secret {
            name: "token".into(),
            hosts: Some(vec![name("exeter")]),
        }];
        site.derived.push("password".into());
        let mut secrets = sealed();
        let password = BTreeMap::from([(name("exeter"), vec![8]), (name("laptop"), vec![9])]);
        secrets.insert((name("site"), "password".into()), password.clone());
        let declared = declare(&files, &stated(), &secrets, &built()).expect("the declaration");
        let settings = &declared.components["site"].settings;
        let token = BTreeMap::from([(name("exeter"), vec![7])]);
        assert_eq!(settings["token"], Setting::Sealed(token));
        assert_eq!(settings["password"], Setting::Sealed(password));
        let site = files.components.get_mut("site").expect("site");
        site.secrets[0].hosts = Some(vec![name("york")]);
        let unplaced = Error::Unplaced {
            component: name("site"),
            secret: "token".into(),
            host: name("york"),
        };
        assert_eq!(refusal(&files, &stated(), &secrets, &built()), unplaced);
    }

    #[test]
    fn a_setting_or_secret_the_kernel_sets_is_refused() {
        let mut files = manifest();
        let site = files.components.get_mut("site").expect("site");
        site.settings.insert(setting::HOST.into(), "exeter".into());
        let reserved = Error::Reserved {
            component: name("site"),
            setting: setting::HOST.into(),
        };
        assert_eq!(refusal(&files, &stated(), &sealed(), &built()), reserved);
        let mut files = manifest();
        let site = files.components.get_mut("site").expect("site");
        site.secrets.push(setting::KEY.into());
        let mut secrets = sealed();
        let key = BTreeMap::from([(name("exeter"), vec![8])]);
        secrets.insert((name("site"), setting::KEY.into()), key);
        let reserved = Error::Reserved {
            component: name("site"),
            setting: setting::KEY.into(),
        };
        assert_eq!(refusal(&files, &stated(), &secrets, &built()), reserved);
        let mut files = manifest();
        let site = files.components.get_mut("site").expect("site");
        site.settings
            .insert(setting::DIRECTORY.into(), "/locket".into());
        let reserved = Error::Reserved {
            component: name("site"),
            setting: setting::DIRECTORY.into(),
        };
        assert_eq!(refusal(&files, &stated(), &sealed(), &built()), reserved);
    }

    #[test]
    fn a_host_with_no_key_is_refused() {
        let mut lacking = built();
        lacking.hosts.remove("laptop");
        let unkeyed = Error::Unkeyed(name("laptop"));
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
        assert!(declared.topics.contains_key(&VISIT));
    }

    #[test]
    fn a_grant_of_a_setting_s_directory_is_the_directory_it_holds() {
        let text = "memory = \"1 MiB\"\n[grants]\nfilesystem = { \"uploads\" = \"write\", \"directory\" = \"read\" }";
        let mut components = stated();
        components.get_mut("site").expect("site").requirements =
            text.parse().expect("a component's file");
        let mut files = manifest();
        let site = files.components.get_mut("site").expect("site");
        site.settings
            .insert("uploads".into(), "/var/lib/uploads".into());
        let mut given = built();
        given
            .settings
            .insert(setting::DIRECTORY.into(), "/locket".into());
        let declared = declare(&files, &components, &sealed(), &given).expect("the declaration");
        let site = &declared.components["site"];
        let granted: Vec<&str> = site.grants.filesystem.keys().map(String::as_str).collect();
        assert_eq!(granted, ["/locket", "/var/lib/uploads"]);
        assert_eq!(
            site.settings[setting::DIRECTORY],
            Setting::Value("/locket".into())
        );
        given.settings.clear();
        let unset = Error::Unset {
            component: name("site"),
            setting: setting::DIRECTORY.into(),
        };
        assert_eq!(refusal(&files, &components, &sealed(), &given), unset);
    }

    // A port of a `sockets` grant that names a setting is the port the setting holds; one whose
    // setting is unset, or holds no port, is refused.
    #[test]
    fn a_port_that_names_a_setting_is_the_port_it_holds() {
        let text = "memory = \"1 MiB\"\n[grants]\nsockets = { listen = [443, \"http\"], loopback = [\"port\"] }";
        let mut components = stated();
        components.get_mut("site").expect("site").requirements =
            text.parse().expect("a component's file");
        let mut files = manifest();
        let site = files.components.get_mut("site").expect("site");
        site.settings.insert("http".into(), "8080".into());
        site.settings.insert("port".into(), "5001".into());
        let declared = declare(&files, &components, &sealed(), &built()).expect("the declaration");
        let sockets = &declared.components["site"].grants.sockets;
        assert_eq!(
            (&sockets.listen[..], &sockets.loopback[..]),
            (&[443, 8080][..], &[5001][..])
        );
        let site = files.components.get_mut("site").expect("site");
        site.settings.insert("port".into(), "a port".into());
        let port = Error::Port {
            component: name("site"),
            setting: "port".into(),
            value: "a port".into(),
        };
        assert_eq!(refusal(&files, &components, &sealed(), &built()), port);
        let site = files.components.get_mut("site").expect("site");
        site.settings.remove("port");
        let unset = Error::Unset {
            component: name("site"),
            setting: "port".into(),
        };
        assert_eq!(refusal(&files, &components, &sealed(), &built()), unset);
        let beyond = "memory = \"1 MiB\"\n[grants]\nsockets = { listen = [70000] }";
        let refused = beyond.parse::<Requirements>();
        assert!(
            matches!(&refused, Err(Error::Value { key, .. }) if key.starts_with("grants.sockets.listen")),
            "{refused:?}"
        );
    }

    #[test]
    fn the_issuer_is_a_component_of_the_locket_with_the_keys_built() {
        let mut manifest = manifest();
        manifest.issuer = Some(name("site"));
        let declared = declare(&manifest, &stated(), &sealed(), &built()).expect("the declaration");
        let issuer = Issuer {
            component: name("site"),
            keys: vec![[3; 32]],
        };
        assert_eq!(declared.issuer, Some(issuer));
        manifest.issuer = Some(name("authentication"));
        let unknown = Error::UnknownIssuer(name("authentication"));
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
            systems: BTreeMap::from([(name("exeter"), vec!["base".into(), "mail-server".into()])]),
            sources: BTreeMap::from([(name("site"), Some("site".into()))]),
            names: vec!["example.org".into()],
            edge: vec![name("exeter")],
        };
        assert_eq!(Build::of(&manifest(), &components), Ok(build));
        let no_edge = Build::of(&manifest(), &stated()).expect("the build");
        assert_eq!(no_edge.edge, Vec::<Name>::new());
    }

    #[test]
    fn what_a_person_reads_of_a_refusal() {
        let platform = "name = \"home\"\n[hosts.exeter]\nplatform = \"arm\"";
        let errors = [
            Error::Syntax {
                line: 2,
                message: "invalid table header".into(),
            },
            platform.parse::<Manifest>().expect_err("a refusal"),
            Error::NoStores,
            Error::Native(name("log")),
            Error::Unstated(name("site")),
            Error::StatedTwice(VISIT),
            Error::SettingTwice {
                component: name("site"),
                setting: "token".into(),
            },
            Error::Reserved {
                component: name("site"),
                setting: "host".into(),
            },
            Error::Unplaced {
                component: name("site"),
                secret: "token".into(),
                host: name("york"),
            },
            Error::Unsealed {
                component: name("site"),
                secret: "token".into(),
                host: name("exeter"),
            },
            Error::Unkeyed(name("laptop")),
            Error::Unset {
                component: name("hypervisor"),
                setting: "guests".into(),
            },
            Error::Port {
                component: name("nix-cache"),
                setting: "port".into(),
                value: "a port".into(),
            },
            Error::UnknownIssuer(name("authentication")),
            Error::Problem(Problem::UnknownHost {
                component: name("log"),
                host: name("bath"),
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
            `site` states the setting `token` twice
            `site` states `host`, which locket sets
            `site`'s secret `token` is sealed to `york`, which it does not run on
            `site`'s secret `token` is not sealed to `exeter`
            `laptop` has no key
            `hypervisor`'s grant names `guests`, which is not set
            `nix-cache`'s grant names `port`, which holds `a port`, not a port
            the issuer `authentication` is no component
            `log` runs on `bath`, which is no host
        "#]]
        .assert_eq(&read);
    }
}
