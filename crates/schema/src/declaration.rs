//! `locket:declaration@3`: the whole system as stated, signed by the locket's key.
//!
//! A [`Declaration`] is `locket.toml` and the worlds, evaluated and built: every host, every
//! component, every topic, and what each component may reach. The `locket` command publishes it
//! as [`Signed`] ([`Signed::sign`]); every kernel applies the newest whose signature the locket's
//! key made and whose serial is above the one it holds ([`Signed::open`]).
//!
//! The routes are a pure function of it. A component's [`World`] lists the interfaces it imports
//! and exports; [`route`] binds an import to the one component that exports it, and [`admits`]
//! says whether a principal may send a request of an interface to a component. Every kernel
//! decides by these and nothing else.
//!
//! [`route`]: Declaration::route
//! [`admits`]: Declaration::admits

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use http::uri::Authority;
use identity::{Format as _, Id, Locket, Sealed, Seed, Signature};
use postcard_schema::Schema;
use postcard_schema::schema::{DataModelType, NamedType, NamedValue};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, IfIsHumanReadable, serde_as};

use crate::interface::HTTP_HANDLER;
use crate::log::Put;
use crate::{
    Event, Hostname, Name, ParseError, Placement, Principal, Result, Retention, TopicName, nix,
};

/// The declaration as published: its encoding, and the locket's key's signature of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Signed {
    /// The encoding of the [`Declaration`].
    pub declaration: Vec<u8>,
    /// The locket's key's signature of `declaration`.
    pub signature: Vec<u8>,
}

/// The prefix of every message the locket's key signs, so its signature over a declaration signs
/// nothing else.
const SIGNED: &[u8] = b"locket 2026-12-08 declaration";

impl Signed {
    /// Returns `declaration` as published: its encoding, and the locket's signature of it.
    ///
    /// The signature is the locket seed's over the encoding behind a prefix the locket's key signs
    /// nothing else under. [`Signed::open`] on the locket's id checks it.
    #[must_use]
    pub fn sign(declaration: &Declaration, locket: &Seed<Locket>) -> Signed {
        let declaration = crate::encode(declaration);
        let signature = locket.sign(&Signed::message(&declaration));
        Signed {
            declaration,
            signature: signature.to_bytes().to_vec(),
        }
    }

    /// Returns the message the locket's key signs for the declaration whose encoding is
    /// `declaration`: the prefix, then the encoding.
    fn message(declaration: &[u8]) -> Vec<u8> {
        [SIGNED, declaration].concat()
    }

    /// Returns the declaration it holds, where the locket whose id is `locket` signed it.
    ///
    /// # Errors
    ///
    /// Returns [`identity::Error::Signature`] where the signature is not the locket's over the
    /// encoding, and [`identity::Error::Decode`] where the encoding is no declaration.
    pub fn open(&self, locket: &Id<Locket>) -> Result<Declaration, identity::Error> {
        let signature = <[u8; 64]>::try_from(self.signature.as_slice())
            .map_err(|_| identity::Error::Signature)?;
        let signature = Signature::from_bytes(&signature);
        locket.verify(&Signed::message(&self.declaration), &signature)?;
        crate::decode(&self.declaration).map_err(|source| identity::Error::Decode {
            format: "declaration",
            source,
        })
    }
}

impl Event for Signed {
    const TOPIC: TopicName = TopicName::from_static("locket:declaration@3");
    type Key = ();

    fn key(&self) {}
}

/// The whole system as stated: hosts, components, topics, and through the components' worlds the
/// routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declaration {
    /// The locket's name.
    pub locket: Name,
    /// One more than the declaration it replaces.
    pub serial: u64,
    /// Each host, by name.
    pub hosts: BTreeMap<Name, Host>,
    /// The hosts of the role `log`, which keep the log, in the order the locket's file states
    /// them: the first begins the log, and Raft elects which leads.
    pub logs: Vec<Name>,
    /// The hosts of the role `object`, which keep the objects the log names, in the order the
    /// locket's file states them.
    pub objects: Vec<Name>,
    /// The builders, in the order the locket's file states them: the first of a platform
    /// realises each derivation of that platform ([`Declaration::builds`]).
    pub builders: Vec<Name>,
    /// The edges, in order: the hosts the locket's hostnames point at, whose components that import
    /// `wasi:http/handler` listen on the ports the hosts' [`hostnames`](Host::hostnames) states.
    pub edges: Vec<Name>,
    /// Each component, by name.
    pub components: BTreeMap<Name, Component>,
    /// Each topic, and what it keeps. A container is a topic.
    pub topics: BTreeMap<TopicName, Retention>,
}

/// A machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Host {
    /// Who it is on the wire: the public half of its endpoint's key, which the key derives.
    pub id: Id<identity::Host>,
    /// What it runs on.
    pub platform: Platform,
    /// The system its modules evaluate to, which `nixos` or `nix-darwin` fetches and switches it
    /// to. `None` for a host that runs its image as it is.
    pub system: Option<Built>,
    /// What makes the machine. `None` for a machine that exists.
    pub machine: Option<Machine>,
    /// Where it keeps objects, as a host of the role `object`: a vendor's bucket; `None` for its
    /// disk, under the kernel's state.
    pub objects: Option<Objects>,
    /// The hostnames its modules serve, as nix states them of its system: each hostname's public
    /// ports, on which the edges serve it, and the port of this host each reaches.
    pub hostnames: BTreeMap<Hostname, BTreeMap<u16, u16>>,
}

impl Host {
    /// Returns the ports of this host its [`hostnames`](Host::hostnames) reaches.
    pub fn reached(&self) -> BTreeSet<u16> {
        self.hostnames
            .values()
            .flat_map(|ports| ports.values().copied())
            .collect()
    }
}

/// A vendor's bucket a host keeps its objects in, and how it reaches it: a token of the host's
/// `object` for `audience`, exchanged at the vendor, as its provider's `access` states it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Objects {
    /// The bucket in its vendor's URL scheme: `gs://acme-home-exeter-objects`.
    pub url: String,
    /// The audience of the host's tokens, which the vendor's exchange admits.
    pub audience: String,
}

/// A store path and the derivation that makes it: a host's system, or an app.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Built {
    /// The store path.
    pub path: nix::StorePath,
    /// The derivation that makes it.
    pub derivation: nix::Derivation,
}

/// The platform of a host, in nix's names.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub enum Platform {
    /// `aarch64-linux`.
    Aarch64Linux,
    /// `x86_64-linux`.
    X86_64Linux,
    /// `aarch64-darwin`.
    Aarch64Darwin,
}

impl Platform {
    /// Returns the platform's name in nix.
    pub const fn as_str(self) -> &'static str {
        match self {
            Platform::Aarch64Linux => "aarch64-linux",
            Platform::X86_64Linux => "x86_64-linux",
            Platform::Aarch64Darwin => "aarch64-darwin",
        }
    }
}

impl fmt::Display for Platform {
    /// Writes the platform's name in nix: `aarch64-linux`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Platform {
    type Err = ParseError;

    /// Parses the platform's name in nix.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for a name that is no platform's.
    fn from_str(text: &str) -> Result<Platform, ParseError> {
        [
            Platform::Aarch64Linux,
            Platform::X86_64Linux,
            Platform::Aarch64Darwin,
        ]
        .into_iter()
        .find(|platform| platform.as_str() == text)
        .ok_or_else(|| {
            ParseError::new(
                "platform: `aarch64-linux`, `x86_64-linux` or `aarch64-darwin`",
                text,
            )
        })
    }
}

/// What makes a host's machine: a component that exports `locket:machine/provider`, the account
/// it makes the machine in, and the settings it makes the machine by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Machine {
    /// The component: `google-cloud`, `hypervisor`.
    pub provider: Name,
    /// The account: a file's stem under `accounts/<provider>/`, or, for a guest, the host it
    /// runs on, its `host`.
    pub account: String,
    /// The provider's settings for the machine, as a TOML inline table: the table `locket.toml`
    /// states under the provider's name less its `account`, which the provider alone reads; or,
    /// for a guest, its [`Guest`](crate::provider::machine::Guest).
    pub settings: String,
}

/// A component: what a kernel runs, where, and what it may reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Component {
    /// What it runs as.
    pub source: Source,
    /// The interfaces it imports and exports.
    pub world: World,
    /// The hosts it runs on, one instance each.
    pub hosts: Vec<Name>,
    /// The hostnames it serves through `reverse-proxy`.
    pub hostnames: Vec<Hostname>,
    /// Its settings, which it reads through `wasi:config`.
    pub settings: BTreeMap<String, Setting>,
    /// What its imports reach.
    pub grants: Grants,
    /// The most memory an instance of it holds, in bytes. A native component holds the kernel's,
    /// and states 0.
    pub memory: u64,
}

impl Component {
    /// Returns whether it runs on `host`.
    pub fn runs_on(&self, host: &str) -> bool {
        self.hosts.iter().any(|placed| placed == host)
    }

    /// Returns the store path and derivation of its WebAssembly, where it is an app.
    pub fn built(&self) -> Option<&Built> {
        match &self.source {
            Source::Store(built) => Some(built),
            Source::Native | Source::Release => None,
        }
    }
}

/// The file of a component's WebAssembly in its directory: `<release>/<name>/` of the release, or
/// its store path.
pub const WASM: &str = "component.wasm";

/// What a component runs as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Source {
    /// Native code linked into the kernel, named in [`native`](crate::native).
    Native,
    /// WebAssembly of the kernel's own release: `<release>/<name>/component.wasm`.
    Release,
    /// WebAssembly in the host's store: `<path>/component.wasm`, an app.
    Store(Built),
}

/// A component's world: the interfaces it imports and exports, each as WIT names it, with its
/// version: `wasi:http/handler@0.3.2`, `locket:log/log@1.0.0`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct World {
    /// The interfaces it imports.
    pub imports: Vec<String>,
    /// The interfaces it exports.
    pub exports: Vec<String>,
}

/// A setting of a component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Setting {
    /// A value.
    Value(String),
    /// A secret, sealed to each host of the component it reaches, by the host's name: the
    /// encoding of `identity::Sealed`, under the host's seed, with the component's name and the
    /// setting's as its two parts of associated data. On a host it does not reach, the component
    /// lacks the setting.
    Sealed(BTreeMap<Name, Vec<u8>>),
}

impl Setting {
    /// Returns `value`, the setting `setting` of the component `component`, sealed to the host
    /// whose seed is `host`: the bytes [`Setting::Sealed`] holds for the host.
    ///
    /// # Examples
    ///
    /// ```
    /// use schema::declaration::Setting;
    /// use schema::identity::{Root, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let sealed = Setting::seal(&host, "secrets", "token", "re_123");
    /// assert_eq!(Setting::open(&host, "secrets", "token", &sealed)?, "re_123");
    /// # Ok::<(), schema::identity::Error>(())
    /// ```
    #[must_use]
    pub fn seal(
        host: &Seed<identity::Host>,
        component: &str,
        setting: &str,
        value: &str,
    ) -> Vec<u8> {
        host.seal(&associated(component, setting), value.as_bytes())
            .encode()
    }

    /// Returns the value [`Setting::seal`] sealed to the host whose seed is `host`, as the
    /// setting `setting` of the component `component`.
    ///
    /// # Errors
    ///
    /// Returns [`identity::Error::Decode`] where `sealed` is no sealed value, and
    /// [`identity::Error::Open`] where it does not open under `host`, `component` and `setting`, or
    /// opens to bytes that are not UTF-8.
    pub fn open(
        host: &Seed<identity::Host>,
        component: &str,
        setting: &str,
        sealed: &[u8],
    ) -> identity::Result<String> {
        let sealed = Sealed::decode(sealed)?;
        let value = host.open(&associated(component, setting), &sealed)?;
        String::from_utf8(value.to_vec()).map_err(|_| identity::Error::Open)
    }
}

/// Returns the associated data a setting is sealed under: the component's name, then the
/// setting's, each a part of its own.
fn associated<'a>(component: &'a str, setting: &'a str) -> [&'a [u8]; 2] {
    [component.as_bytes(), setting.as_bytes()]
}

/// What a component's imports reach, each port of `sockets` a `P`. An import with no grant
/// reaches nothing.
///
/// `component.toml` states it as its table `grants`, each mode and use as its word, and each port
/// as the file's own type; the declaration holds each port as its number.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Grants<P = u16> {
    /// `wasi:filesystem`: paths of the host, each read or written.
    #[serde_as(as = "BTreeMap<_, IfIsHumanReadable<DisplayFromStr>>")]
    pub filesystem: BTreeMap<String, Mode>,
    /// `wasi:filesystem`: a directory of the component's own, at `/state`, which its host keeps.
    pub state: bool,
    /// `wasi:sockets`.
    pub sockets: Sockets<P>,
    /// `wasi:http/client`: the authorities it sends requests to, each over `https`, at its port or
    /// at 443 where it states none.
    #[serde_as(as = "Vec<DisplayFromStr>")]
    pub http: Vec<Authority>,
    /// `locket:proc`: the programs it runs, by name.
    pub proc: Vec<String>,
    /// The names of the P-256 keys it holds itself, each sealed to each of its hosts as the setting
    /// of its name, PKCS #8 in PEM: the key `locket:identity` signs with by that name. A key is
    /// held where a library it uses signs only with a key in memory; every other signature is
    /// `locket:identity`'s.
    pub keys: Vec<String>,
    /// `locket:identity`: the audiences it asks tokens for.
    pub audiences: Vec<String>,
    /// `locket:log`: the topics it reads or writes.
    #[serde_as(as = "BTreeMap<_, IfIsHumanReadable<DisplayFromStr>>")]
    pub topics: BTreeMap<TopicName, Mode>,
    /// `locket:blobstore`: the containers it reads or writes.
    #[serde_as(as = "BTreeMap<_, IfIsHumanReadable<DisplayFromStr>>")]
    pub containers: BTreeMap<TopicName, Mode>,
}

impl<P> Default for Grants<P> {
    /// Returns the grants of nothing.
    fn default() -> Grants<P> {
        Grants {
            filesystem: BTreeMap::new(),
            state: false,
            sockets: Sockets::default(),
            http: Vec::new(),
            proc: Vec::new(),
            keys: Vec::new(),
            audiences: Vec::new(),
            topics: BTreeMap::new(),
            containers: BTreeMap::new(),
        }
    }
}

impl<P: Schema> Schema for Grants<P> {
    /// The shape the derive writes, each authority of `http` as its text.
    const SCHEMA: &'static NamedType = &NamedType {
        name: "Grants",
        ty: &DataModelType::Struct(&[
            &NamedValue {
                name: "filesystem",
                ty: <BTreeMap<String, Mode>>::SCHEMA,
            },
            &NamedValue {
                name: "state",
                ty: bool::SCHEMA,
            },
            &NamedValue {
                name: "sockets",
                ty: <Sockets<P>>::SCHEMA,
            },
            &NamedValue {
                name: "http",
                ty: <Vec<String>>::SCHEMA,
            },
            &NamedValue {
                name: "proc",
                ty: <Vec<String>>::SCHEMA,
            },
            &NamedValue {
                name: "keys",
                ty: <Vec<String>>::SCHEMA,
            },
            &NamedValue {
                name: "audiences",
                ty: <Vec<String>>::SCHEMA,
            },
            &NamedValue {
                name: "topics",
                ty: <BTreeMap<TopicName, Mode>>::SCHEMA,
            },
            &NamedValue {
                name: "containers",
                ty: <BTreeMap<TopicName, Mode>>::SCHEMA,
            },
        ]),
    };
}

impl<P> Grants<P> {
    /// Returns whether the grants let the component reach `topic` so: one it reads it may read,
    /// and one it writes it may read and write. A container is a topic.
    pub fn uses(&self, topic: &TopicName, how: Mode) -> bool {
        [self.topics.get(topic), self.containers.get(topic)]
            .into_iter()
            .flatten()
            .any(|granted| matches!((granted, how), (Mode::Write, _) | (Mode::Read, Mode::Read)))
    }
}

/// How a component reaches a path, a topic or a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Mode {
    /// It reads.
    Read,
    /// It reads and writes.
    Write,
}

impl fmt::Display for Mode {
    /// Writes the mode as a verb: `read`, `write`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mode::Read => "read",
            Mode::Write => "write",
        })
    }
}

impl FromStr for Mode {
    type Err = ParseError;

    /// Parses the mode as [`Display`](fmt::Display) writes it.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for any other word.
    fn from_str(text: &str) -> Result<Mode, ParseError> {
        match text {
            "read" => Ok(Mode::Read),
            "write" => Ok(Mode::Write),
            _ => Err(ParseError::new("mode: `read` or `write`", text)),
        }
    }
}

/// What `wasi:sockets` reaches, each port a `P`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[serde(default, deny_unknown_fields)]
pub struct Sockets<P = u16> {
    /// The TCP ports it listens on for any address: each derives a rule of its hosts' firewalls.
    pub listen: Vec<P>,
    /// The TCP ports it listens on for the loopback address alone: none derives a firewall rule.
    pub loopback: Vec<P>,
    /// The addresses it connects to, each `host:port`.
    pub connect: Vec<String>,
    /// The ports of the hosts' [`hostnames`](Host::hostnames): on an edge, it listens on each
    /// public port any host states; on any host, it connects to each port of the loopback address
    /// its own host's hostnames reach.
    pub hostnames: bool,
}

impl<P> Default for Sockets<P> {
    /// Returns the sockets of nothing.
    fn default() -> Sockets<P> {
        Sockets {
            listen: Vec::new(),
            loopback: Vec::new(),
            connect: Vec::new(),
            hostnames: false,
        }
    }
}

impl Declaration {
    /// Returns whether it supersedes the declaration of serial `held`, or none: whether a host
    /// that holds that one applies it. A declaration supersedes one of a lower serial alone.
    pub fn supersedes(&self, held: Option<u64>) -> bool {
        held.is_none_or(|held| self.serial > held)
    }

    /// Returns the components whose world exports `interface`.
    pub fn exporters(&self, interface: &str) -> Vec<&str> {
        self.components
            .iter()
            .filter(|(_, component)| lists(&component.world.exports, interface))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Returns the components a route may bind `component`'s import of `interface` to: those that
    /// export it, where `component`'s world imports it.
    fn routes(&self, component: &str, interface: &str) -> Vec<&str> {
        let imports = |component: &Component| lists(&component.world.imports, interface);
        if self.components.get(component).is_some_and(imports) {
            self.exporters(interface)
        } else {
            Vec::new()
        }
    }

    /// Returns the one component that serves `interface` to `component`, whose world imports it.
    ///
    /// Returns `None` where the world does not import it, or where no component or several
    /// export it: several are chosen among by a request's name, an event's topic or a
    /// provider's resource.
    pub fn route(&self, component: &str, interface: &str) -> Option<&str> {
        match self.routes(component, interface)[..] {
            [exporter] => Some(exporter),
            _ => None,
        }
    }

    /// Returns the host that serves a request for `component` sent from `from`: `from` where it
    /// runs there; else its first host of `from`'s platform; else its first.
    ///
    /// Returns `None` for a component no host runs.
    pub fn host<'a>(&'a self, component: &str, from: &'a str) -> Option<&'a str> {
        let component = self.components.get(component)?;
        if component.runs_on(from) {
            return Some(from);
        }
        let platform = |host: &str| self.hosts.get(host).map(|host| host.platform);
        let from = platform(from);
        let same = component
            .hosts
            .iter()
            .find(|host| from.is_some() && platform(host) == from);
        same.or(component.hosts.first()).map(Name::as_str)
    }

    /// Returns what `host` holds in its store: its system and each app placed on it.
    pub fn holds<'a>(&'a self, host: &str) -> impl Iterator<Item = &'a Built> {
        let system = self.hosts.get(host).and_then(|host| host.system.as_ref());
        let apps = self
            .components
            .values()
            .filter(move |component| component.runs_on(host))
            .filter_map(Component::built);
        system.into_iter().chain(apps)
    }

    /// Returns what the builder `host` makes: each [`Built`] the declaration states whose
    /// derivation builds on a platform `host` is the first builder of.
    pub fn builds<'a>(&'a self, host: &str) -> impl Iterator<Item = &'a Built> {
        let first = |platform: Platform| {
            self.builders
                .iter()
                .find(|builder| self.hosts.get(*builder).map(|b| b.platform) == Some(platform))
        };
        let builds = move |built: &&Built| {
            first(built.derivation.platform).is_some_and(|builder| builder == host)
        };
        let systems = self.hosts.values().filter_map(|host| host.system.as_ref());
        let apps = self.components.values().filter_map(Component::built);
        let mut seen = BTreeSet::new();
        systems
            .chain(apps)
            .filter(builds)
            .filter(move |built| seen.insert(&built.path))
    }

    /// Returns whether the declaration places `placement`'s component on its host.
    pub fn places(&self, placement: &Placement) -> bool {
        self.components
            .get(placement.component.as_str())
            .is_some_and(|component| component.runs_on(&placement.host))
    }

    /// Returns whether `principal` may send a request of `interface` to the component `target`.
    ///
    /// The operator may send any. A component may, where the declaration places it, its world
    /// imports `interface`, and `target` exports it: where a route binds its import to `target`.
    pub fn admits(&self, principal: &Principal, target: &str, interface: &str) -> bool {
        match principal {
            Principal::Operator => true,
            Principal::Component(placement) => {
                self.places(placement)
                    && self
                        .routes(&placement.component, interface)
                        .contains(&target)
            }
        }
    }

    /// Returns whether the component placed at `placement` is granted to reach `topic` so.
    pub fn uses(&self, placement: &Placement, topic: &TopicName, how: Mode) -> bool {
        self.places(placement)
            && self
                .components
                .get(placement.component.as_str())
                .is_some_and(|component| component.grants.uses(topic, how))
    }

    /// Returns whether `principal` is granted to reach `topic` so: the operator every topic, a
    /// component as [`Declaration::uses`] states.
    pub fn grants(&self, principal: &Principal, topic: &TopicName, how: Mode) -> bool {
        match principal {
            Principal::Operator => true,
            Principal::Component(placement) => self.uses(placement, topic, how),
        }
    }

    /// Returns whether `principal` may append `put`, where it is granted its topic. Of one of
    /// locket's own topics, a put's value is its topic's event and its key the event's own, and
    /// a removal has no value; the operator writes any key, a component a key its host may
    /// write by the rule of the topic's event ([`Event::writes`]). Any put of another topic is
    /// written.
    pub fn writes(&self, principal: &Principal, put: &Put) -> bool {
        let host = principal.placement().map(|placement| &placement.host);
        crate::writes(self, host, put)
    }

    /// Returns every container a component is granted.
    pub fn containers(&self) -> BTreeSet<&TopicName> {
        self.components
            .values()
            .flat_map(|component| component.grants.containers.keys())
            .collect()
    }

    /// Returns where a request for the DNS name `name`, sent from the host `from`, is delivered:
    /// to the component whose `hostnames` hold it, on `from` where it runs there and else on its
    /// first host; or, for a name of a host's [`hostnames`](Host::hostnames), to the component on
    /// that host whose world imports and exports `wasi:http/handler`.
    ///
    /// Returns `None` for a name nothing serves, or a name of a host that runs no such component.
    pub fn named(&self, name: &str, from: &str) -> Option<Placement> {
        let app = self
            .components
            .iter()
            .find(|(_, component)| component.hostnames.iter().any(|served| served == name));
        if let Some((component, _)) = app {
            let host = self.host(component, from)?;
            return Some(Placement {
                component: component.clone(),
                host: host.parse().ok()?,
            });
        }
        let (host, _) = self
            .hosts
            .iter()
            .find(|(_, host)| host.hostnames.contains_key(name))?;
        let (component, _) = self.components.iter().find(|(_, component)| {
            component.runs_on(host)
                && lists(&component.world.imports, HTTP_HANDLER)
                && lists(&component.world.exports, HTTP_HANDLER)
        })?;
        Some(Placement {
            component: component.clone(),
            host: host.clone(),
        })
    }

    /// Returns whether `principal` may send a request for the DNS name `name` through its
    /// imported `wasi:http/handler`: any that imports it, for a component's name; for a name of
    /// a host's [`hostnames`](Host::hostnames), the component it is delivered to, on an edge, alone.
    pub fn admits_name(&self, principal: &Principal, name: &str) -> bool {
        let networked = self
            .hosts
            .values()
            .any(|host| host.hostnames.contains_key(name));
        if !networked {
            return true;
        }
        let Principal::Component(sender) = principal else {
            return false;
        };
        self.edges.contains(&sender.host)
            && self
                .named(name, sender.host.as_str())
                .is_some_and(|placement| placement.component == sender.component)
    }

    /// Returns the public ports the hosts' [`hostnames`](Host::hostnames) states, on which the edges
    /// serve them.
    pub fn public(&self) -> BTreeSet<u16> {
        self.hosts
            .values()
            .flat_map(|host| host.hostnames.values().flat_map(BTreeMap::keys).copied())
            .collect()
    }

    /// Returns the hosts that keep the log, the first leading.
    pub fn logs(&self) -> Vec<&str> {
        self.logs.iter().map(Name::as_str).collect()
    }

    /// Returns the hosts that keep the objects the log names.
    pub fn objects(&self) -> Vec<&str> {
        self.objects.iter().map(Name::as_str).collect()
    }
}

/// Returns whether `interfaces` lists `interface`.
fn lists(interfaces: &[String], interface: &str) -> bool {
    interfaces.iter().any(|listed| listed == interface)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use expect_test::expect;
    use proptest::prelude::*;

    use super::*;
    use crate::certificate::Certificate;
    use crate::interface;
    use crate::kernel::{Diagnostic, Status};
    use crate::native::{KERNEL, LOG};
    use crate::nix::{Build, Switch};
    use crate::test::{CLOUD, GUEST, HOSTNAME, LAPTOP, LOCKET, SITE, built};

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    /// Returns the seed of the locket `home` under the root seed of the simulation of `seed`.
    fn locket(seed: u8) -> Seed<Locket> {
        crate::test::root(seed.into()).child(&name("home"))
    }

    /// The hostname `guest`'s modules serve, on the public ports 25 and 443.
    const MAIL: Hostname = Hostname::from_static("mail.example.org");

    #[test]
    fn the_grants_schema_names_each_field_of_the_grants() {
        let Grants::<u16> {
            filesystem: _,
            state: _,
            sockets: _,
            http: _,
            proc: _,
            keys: _,
            audiences: _,
            topics: _,
            containers: _,
        } = Grants::default();
        let DataModelType::Struct(fields) = <Grants<u16>>::SCHEMA.ty else {
            panic!("the grants are a struct");
        };
        let names: Vec<&str> = fields.iter().map(|field| field.name).collect();
        let stated = [
            "filesystem",
            "state",
            "sockets",
            "http",
            "proc",
            "keys",
            "audiences",
            "topics",
            "containers",
        ];
        assert_eq!(names, stated);
    }

    /// The component that handles `wasi:http/handler`, on `cloud` and `guest`.
    const PROXY: Name = Name::from_static("reverse-proxy");

    /// Returns the canonical declaration with `guest`'s modules serving [`MAIL`] from its ports
    /// 10025 and 10443, and [`PROXY`].
    fn declaration() -> Declaration {
        let mut declaration = crate::test::declaration();
        let guest = declaration.hosts.get_mut(&GUEST).expect("the guest");
        let ports = BTreeMap::from([(25, 10025), (443, 10443)]);
        guest.hostnames.insert(MAIL, ports);
        let handler = vec![HTTP_HANDLER.to_owned()];
        let proxy = Component {
            source: Source::Release,
            world: World {
                imports: handler.clone(),
                exports: handler,
            },
            hosts: vec![CLOUD, GUEST],
            hostnames: Vec::new(),
            ..declaration.components[&SITE].clone()
        };
        declaration.components.insert(PROXY, proxy);
        declaration
    }

    /// Returns the seed of the canonical locket.
    fn canonical() -> Seed<Locket> {
        crate::test::root(0).child(&LOCKET)
    }

    #[test]
    fn a_declaration_opens_only_under_the_lockets_id() {
        let signed = Signed::sign(&declaration(), &canonical());
        let opened = signed.open(&canonical().id());
        assert_eq!(opened.expect("the locket signed it"), declaration());
        let other = crate::test::root(1).child(&LOCKET).id();
        assert_matches!(signed.open(&other), Err(identity::Error::Signature));
    }

    #[test]
    fn a_declaration_supersedes_none_and_one_of_a_lower_serial_alone() {
        let declaration = Declaration {
            serial: 2,
            ..declaration()
        };
        let held = [None, Some(1), Some(2), Some(3)];
        let superseded = held.map(|held| declaration.supersedes(held));
        assert_eq!(superseded, [true, true, false, false]);
    }

    #[test]
    fn a_signature_of_the_bare_encoding_does_not_open() {
        let encoding = crate::encode(&declaration());
        let signed = Signed {
            signature: canonical().sign(&encoding).to_bytes().to_vec(),
            declaration: encoding,
        };
        assert_matches!(
            signed.open(&canonical().id()),
            Err(identity::Error::Signature)
        );
    }

    #[test]
    fn a_route_binds_an_import_to_its_one_exporter() {
        let mut declaration = declaration();
        assert_eq!(declaration.route(KERNEL, interface::LOG), Some(LOG));
        assert_eq!(declaration.route(&SITE, interface::LOG), None);
        let log = declaration.components[LOG].clone();
        declaration
            .components
            .insert(Name::from_static("replica"), log);
        assert_eq!(declaration.route(KERNEL, interface::LOG), None);
    }

    #[test]
    fn a_component_is_admitted_only_along_its_routes() {
        let declaration = declaration();
        let components = &declaration.components;
        let worlds = components.values().map(|component| &component.world);
        let interfaces: BTreeSet<&String> = worlds
            .flat_map(|world| world.imports.iter().chain(&world.exports))
            .collect();
        for (name, sender) in components {
            for host in declaration.hosts.keys() {
                let placement = Placement {
                    component: name.clone(),
                    host: host.clone(),
                };
                let principal = Principal::Component(placement);
                for (target, exporter) in components {
                    for &interface in &interfaces {
                        let routed = sender.runs_on(host)
                            && sender.world.imports.contains(interface)
                            && exporter.world.exports.contains(interface);
                        let admitted = declaration.admits(&principal, target, interface);
                        assert_eq!(admitted, routed, "{principal} to {target} by {interface}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_operator_is_admitted_everywhere() {
        let declaration = declaration();
        for (target, component) in &declaration.components {
            let world = &component.world;
            for interface in world.imports.iter().chain(&world.exports) {
                assert!(declaration.admits(&Principal::Operator, target, interface));
            }
        }
        for topic in declaration.topics.keys() {
            for how in [Mode::Read, Mode::Write] {
                assert!(declaration.grants(&Principal::Operator, topic, how));
            }
        }
    }

    #[test]
    fn a_request_is_served_on_the_senders_host_first() {
        let mut declaration = declaration();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.hosts = vec![LAPTOP, CLOUD];
        assert_eq!(declaration.host(&SITE, "laptop"), Some("laptop"));
        assert_eq!(declaration.host(&SITE, "guest"), Some("cloud"));
        assert_eq!(declaration.host(&SITE, "elsewhere"), Some("laptop"));
        assert_eq!(declaration.host("unplaced", "guest"), None);
    }

    #[test]
    fn a_hostname_is_delivered_to_the_component_that_serves_it() {
        let declaration = declaration();
        let site = Placement {
            component: SITE,
            host: CLOUD,
        };
        let proxy = Placement {
            component: PROXY,
            host: GUEST,
        };
        assert_eq!(declaration.named(&HOSTNAME, "guest"), Some(site));
        assert_eq!(declaration.named(&MAIL, "cloud"), Some(proxy));
        assert_eq!(declaration.named("unserved.example.org", "cloud"), None);
    }

    #[test]
    fn a_modules_hostname_is_admitted_from_an_edge_alone() {
        let declaration = declaration();
        let on = |component: Name, host: Name| Principal::Component(Placement { component, host });
        assert!(declaration.admits_name(&on(PROXY, CLOUD), &MAIL));
        for other in &[on(PROXY, GUEST), on(SITE, CLOUD), Principal::Operator] {
            assert!(!declaration.admits_name(other, &MAIL), "{other}");
            assert!(declaration.admits_name(other, &HOSTNAME), "{other}");
        }
    }

    #[test]
    fn a_builder_builds_each_path_of_its_platform_once() {
        let mut declaration = declaration();
        let site = declaration.components[&SITE].clone();
        declaration
            .components
            .insert(Name::from_static("mirror"), site);
        let builds = |host: &str| declaration.builds(host).cloned().collect::<Vec<_>>();
        let linux = |name: &str| built(name, Platform::Aarch64Linux);
        let systems = [
            linux("system-cloud-1"),
            linux("system-guest-1"),
            linux("site"),
        ];
        assert_eq!(builds("guest"), systems);
        assert_eq!(
            builds("laptop"),
            [built("system-laptop-1", Platform::Aarch64Darwin)]
        );
        assert_eq!(builds("cloud"), Vec::new());
    }

    #[test]
    fn a_host_holds_its_system_and_its_apps() {
        let declaration = declaration();
        let held: Vec<&Built> = declaration.holds("cloud").collect();
        let linux = |name: &str| built(name, Platform::Aarch64Linux);
        assert_eq!(held, [&linux("system-cloud-1"), &linux("site")]);
    }

    /// Returns the component `kernel` on `host`.
    fn kernel(host: &Name) -> Principal {
        Principal::Component(Placement {
            component: Name::from_static(KERNEL),
            host: host.clone(),
        })
    }

    /// Returns the put of `value` as `key` of `topic`: its removal where there is none.
    fn put(topic: &TopicName, key: &str, value: Option<Vec<u8>>) -> Put {
        Put {
            topic: topic.clone(),
            key: key.to_owned(),
            value,
            when: None,
        }
    }

    #[test]
    fn a_hosts_status_and_switch_are_written_by_that_host_alone() {
        let declaration = crate::test::declaration();
        let switch = |host: &Name| Switch {
            host: host.clone(),
            serial: declaration.serial,
            system: None,
            stage: nix::Stage::Fetching,
        };
        for host in [CLOUD, GUEST, LAPTOP] {
            for key in [CLOUD, GUEST, LAPTOP] {
                let puts = [
                    Put::set(&crate::test::status(&declaration, &key)),
                    Put::delete::<Status>(&key),
                    Put::set(&switch(&key)),
                    Put::delete::<Switch>(&key),
                ];
                for put in puts {
                    let writes = declaration.writes(&kernel(&host), &put);
                    assert_eq!(writes, host == key, "{host}: `{key}` of `{}`", put.topic);
                }
            }
        }
    }

    #[test]
    fn a_build_is_written_by_the_first_builder_of_its_platform_alone() {
        let mut declaration = crate::test::declaration();
        let linux = built("system-cloud-1", Platform::Aarch64Linux)
            .derivation
            .path;
        let darwin = built("system-laptop-1", Platform::Aarch64Darwin)
            .derivation
            .path;
        let unstated = built("elsewhere", Platform::Aarch64Linux).derivation.path;
        let writes = |declaration: &Declaration, host: &Name, key: &nix::StorePath| {
            let build = Build {
                derivation: key.clone(),
                serial: declaration.serial,
                stage: nix::BuildStage::Building,
            };
            declaration.writes(&kernel(host), &Put::set(&build))
        };
        for (host, key, written) in [
            (GUEST, &linux, true),
            (GUEST, &darwin, false),
            (GUEST, &unstated, false),
            (LAPTOP, &darwin, true),
            (LAPTOP, &linux, false),
            (CLOUD, &linux, false),
        ] {
            assert_eq!(writes(&declaration, &host, key), written, "{host}: `{key}`");
        }
        declaration.builders.insert(0, CLOUD);
        assert!(writes(&declaration, &CLOUD, &linux));
        assert!(!writes(&declaration, &GUEST, &linux));
    }

    #[test]
    fn a_key_that_does_not_parse_as_its_events_is_written_by_nobody() {
        let declaration = crate::test::declaration();
        for (topic, key) in [
            (Status::TOPIC, "not a name"),
            (Build::TOPIC, "cloud"),
            (Certificate::TOPIC, "cloud"),
            (Diagnostic::TOPIC, "cloud"),
            (Signed::TOPIC, "cloud"),
        ] {
            assert!(
                !declaration.writes(&kernel(&CLOUD), &put(&topic, key, None)),
                "`{key}` of `{topic}`"
            );
        }
        assert!(declaration.writes(&kernel(&CLOUD), &put(&Diagnostic::TOPIC, "", None)));
    }

    #[test]
    fn a_put_whose_value_is_not_its_keys_event_is_written_by_nobody() {
        let declaration = crate::test::declaration();
        let guest = crate::encode(&crate::test::status(&declaration, &GUEST));
        let line = crate::encode(&Diagnostic {
            component: SITE,
            line: String::from("a line"),
            lost: 0,
        });
        for principal in [kernel(&GUEST), Principal::Operator] {
            let honest = put(&Status::TOPIC, "guest", Some(guest.clone()));
            assert!(declaration.writes(&principal, &honest), "{principal}");
            for refused in [
                put(&Status::TOPIC, "cloud", Some(guest.clone())),
                put(&Status::TOPIC, "guest", Some(vec![0xff])),
                put(&Status::TOPIC, "guest", Some(line.clone())),
                put(&Diagnostic::TOPIC, "guest", Some(line.clone())),
            ] {
                assert!(
                    !declaration.writes(&principal, &refused),
                    "{principal}: `{}` of `{}`",
                    refused.key,
                    refused.topic
                );
            }
        }
        let published = put(&Diagnostic::TOPIC, "", Some(line));
        assert!(declaration.writes(&kernel(&GUEST), &published));
    }

    #[test]
    fn the_operator_writes_any_key_and_a_component_any_key_of_a_topic_not_lockets() {
        let declaration = crate::test::declaration();
        let notes = TopicName::from_static("site:notes@1");
        for (topic, key) in [(Status::TOPIC, "guest"), (Build::TOPIC, "anything")] {
            assert!(declaration.writes(&Principal::Operator, &put(&topic, key, None)));
        }
        let note = put(&notes, "cloud", Some(vec![1]));
        assert!(declaration.writes(&kernel(&GUEST), &note));
    }

    #[test]
    fn a_read_grant_reads_and_a_write_grant_reads_and_writes() {
        let named = TopicName::from_static("site:uploads");
        let granted = |mode| BTreeMap::from([(named.clone(), mode)]);
        let uses = |grants: Grants| [Mode::Read, Mode::Write].map(|how| grants.uses(&named, how));
        for mode in [Mode::Read, Mode::Write] {
            let topic = Grants {
                topics: granted(mode),
                ..Grants::default()
            };
            let container = Grants {
                containers: granted(mode),
                ..Grants::default()
            };
            let expected = [true, mode == Mode::Write];
            assert_eq!(uses(topic), expected);
            assert_eq!(uses(container), expected);
        }
        assert_eq!(uses(Grants::default()), [false, false]);
    }

    #[test]
    fn the_public_ports_are_those_the_hostnames_state() {
        let declaration = declaration();
        assert_eq!(declaration.public(), BTreeSet::from([25, 443]));
        assert_eq!(
            declaration.hosts[&GUEST].reached(),
            BTreeSet::from([10025, 10443])
        );
        assert_eq!(declaration.hosts[&CLOUD].reached(), BTreeSet::new());
    }

    #[test]
    fn a_sealed_setting_opens_only_for_its_host_component_and_name() {
        let (cloud, guest) = (canonical().child(&CLOUD), canonical().child(&GUEST));
        let sealed = Setting::seal(&cloud, "secrets", "token", "re_123");
        let opened = Setting::open(&cloud, "secrets", "token", &sealed);
        assert_eq!(opened.expect("its host, component and name"), "re_123");
        for (host, component, setting) in [
            (&guest, "secrets", "token"),
            (&cloud, "site", "token"),
            (&cloud, "secrets", "key"),
        ] {
            let opened = Setting::open(host, component, setting, &sealed);
            assert_matches!(opened, Err(identity::Error::Open));
        }
    }

    /// Returns the declaration of the locket `home` with `serial`, which states nothing else.
    fn empty(serial: u64) -> Declaration {
        Declaration {
            locket: name("home"),
            serial,
            hosts: BTreeMap::new(),
            logs: Vec::new(),
            objects: Vec::new(),
            builders: Vec::new(),
            edges: Vec::new(),
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
        }
    }

    proptest! {
        // A locket's signature over one declaration opens under its own id alone, and over that
        // declaration alone.
        #[test]
        fn a_declaration_opens_under_its_locket_alone(
            seed in any::<u8>(),
            other in any::<u8>(),
            serial in any::<u64>(),
            elsewhere in any::<u64>(),
        ) {
            prop_assume!(seed != other && serial != elsewhere);
            let (seed, other) = (locket(seed), locket(other));
            let declaration = empty(serial);
            let signed = Signed::sign(&declaration, &seed);
            let id = seed.id();
            prop_assert_eq!(signed.open(&id).expect("it opens"), declaration);
            let moved = Signed {
                declaration: crate::encode(&empty(elsewhere)),
                ..signed.clone()
            };
            prop_assert!(matches!(moved.open(&id), Err(identity::Error::Signature)));
            prop_assert!(matches!(signed.open(&other.id()), Err(identity::Error::Signature)));
            let unprefixed = Signed {
                signature: seed.sign(&signed.declaration).to_bytes().to_vec(),
                ..signed.clone()
            };
            prop_assert!(matches!(unprefixed.open(&id), Err(identity::Error::Signature)));
            let cut = Signed {
                signature: signed.signature[1..].to_vec(),
                ..signed
            };
            prop_assert!(matches!(cut.open(&id), Err(identity::Error::Signature)));
        }
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Signed f080ca28107b4521
            Declaration e7ce65cf2beadcb1
            Host 984af3fb9c0d5e4e
            Platform 91d79741f9eda383
            Machine b8be30b0b91c6c78
            Component 319a3ad4c2b7a537
            Source 34d66e49ac0b9c37
            World 8f906a1f47187c91
            Setting 7abaeaeaa71feb77
            Grants fef7af76e4c5ffb7
            Mode 1d104b3630824737
            Sockets f3b0631554cecc95
        "#]]
        .assert_eq(&schemas!(
            Signed,
            Declaration,
            Host,
            Platform,
            Machine,
            Component,
            Source,
            World,
            Setting,
            Grants,
            Mode,
            Sockets,
        ));
    }
}
