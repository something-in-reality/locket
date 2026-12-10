//! `locket:declaration@2`: the whole system as stated, signed by the locket's key.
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

use identity::{Format as _, Id, Locket, Sealed, Seed, Signature};
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, IfIsHumanReadable, serde_as};

use crate::interface::{HTTP_HANDLER, KEYVALUE_WATCHER};
use crate::{Error, Event, Name, Placement, Principal, Result, Retention, TopicName, nix};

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
    /// Returns [`Error::Reject`] where the signature is not the locket's over the encoding, or the
    /// encoding is no declaration.
    pub fn open(&self, locket: &Id<Locket>) -> Result<Declaration> {
        let unsigned = || Error::Reject("the declaration is not signed by the locket's key".into());
        let signature = <[u8; 64]>::try_from(self.signature.as_slice()).map_err(|_| unsigned())?;
        let signature = Signature::from_bytes(&signature);
        locket
            .verify(&Signed::message(&self.declaration), &signature)
            .map_err(|_| unsigned())?;
        crate::decode(&self.declaration)
    }
}

impl Event for Signed {
    const TOPIC: TopicName = TopicName::from_static("locket:declaration@2");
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
    /// them: the first leads.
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
    pub hostnames: BTreeMap<String, BTreeMap<u16, u16>>,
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
    type Err = Error;

    /// Parses the platform's name in nix.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] for a name that is no platform's.
    fn from_str(text: &str) -> Result<Platform> {
        [
            Platform::Aarch64Linux,
            Platform::X86_64Linux,
            Platform::Aarch64Darwin,
        ]
        .into_iter()
        .find(|platform| platform.as_str() == text)
        .ok_or_else(|| {
            Error::Reject(format!(
                "expected `aarch64-linux`, `x86_64-linux` or `aarch64-darwin`, found `{text}`"
            ))
        })
    }
}

/// What makes a host's machine: a component that exports `locket:machine/provider`, the account
/// it makes the machine in, and the settings it makes the machine by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Machine {
    /// The component: `google-cloud`, `hypervisor`.
    pub provider: Name,
    /// The account: a file's stem under `accounts/<provider>/`, or, for a provider placed on
    /// hosts, the host it runs on.
    pub account: String,
    /// The provider's settings for the machine: the table `locket.toml` states under the
    /// provider's name, less its `account`, as a TOML inline table, which the provider alone
    /// reads.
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
    pub hostnames: Vec<String>,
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
/// version: `wasi:http/handler@0.3.2`, `locket:keyvalue/store@0.1.0`.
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[serde(default, deny_unknown_fields)]
pub struct Grants<P = u16> {
    /// `wasi:filesystem`: paths of the host, each read or written.
    #[serde_as(as = "BTreeMap<_, IfIsHumanReadable<DisplayFromStr>>")]
    pub filesystem: BTreeMap<String, Mode>,
    /// `wasi:filesystem`: a directory of the component's own, at `/state`, which its host keeps.
    pub state: bool,
    /// `wasi:sockets`.
    pub sockets: Sockets<P>,
    /// `wasi:http/client`: the hosts it sends requests to.
    pub http: Vec<String>,
    /// `locket:proc`: the programs it runs, by name.
    pub proc: Vec<String>,
    /// The key its host derives for it, which it reads as the setting `key`.
    pub key: bool,
    /// `locket:identity`: the audiences it asks tokens for.
    pub audiences: Vec<String>,
    /// `locket:keyvalue`: the topics it uses, and how.
    #[serde_as(as = "BTreeMap<_, BTreeSet<IfIsHumanReadable<DisplayFromStr>>>")]
    pub topics: BTreeMap<TopicName, BTreeSet<Use>>,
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
            key: false,
            audiences: Vec::new(),
            topics: BTreeMap::new(),
            containers: BTreeMap::new(),
        }
    }
}

impl<P> Grants<P> {
    /// Returns whether the grants let the component use `topic` so. A container is a topic: one
    /// it reads it may read, and one it writes it may read and produce.
    pub fn uses(&self, topic: &TopicName, how: Use) -> bool {
        let stated = self
            .topics
            .get(topic)
            .is_some_and(|uses| uses.contains(&how));
        let contained = matches!(
            (self.containers.get(topic), how),
            (Some(_), Use::Read) | (Some(Mode::Write), Use::Produce)
        );
        stated || contained
    }
}

/// How a component reaches a path or a container.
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
    type Err = Error;

    /// Parses the mode as [`Display`](fmt::Display) writes it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] for any other word.
    fn from_str(text: &str) -> Result<Mode> {
        match text {
            "read" => Ok(Mode::Read),
            "write" => Ok(Mode::Write),
            _ => Err(Error::Reject(format!(
                "expected `read` or `write`, found `{text}`"
            ))),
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

/// How a component uses a topic.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub enum Use {
    /// It publishes the topic's events.
    Produce,
    /// It reads the topic as a bucket of `locket:keyvalue`.
    Read,
    /// It is told each key's newest event, through its export `locket:keyvalue/watcher`.
    Watch,
}

impl Use {
    /// Returns the export a component that uses a topic so is told its events through, where it
    /// is told them.
    const fn handler(self) -> Option<&'static str> {
        match self {
            Use::Produce | Use::Read => None,
            Use::Watch => Some(KEYVALUE_WATCHER),
        }
    }
}

impl fmt::Display for Use {
    /// Writes the use as a verb: `produce`, `read`, `watch`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Use::Produce => "produce",
            Use::Read => "read",
            Use::Watch => "watch",
        })
    }
}

impl FromStr for Use {
    type Err = Error;

    /// Parses the use as [`Display`](fmt::Display) writes it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] for any other word.
    fn from_str(text: &str) -> Result<Use> {
        [Use::Produce, Use::Read, Use::Watch]
            .into_iter()
            .find(|how| how.to_string() == text)
            .ok_or_else(|| {
                Error::Reject(format!(
                    "expected `produce`, `read` or `watch`, found `{text}`"
                ))
            })
    }
}

/// What keeps a declaration from being applied.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, thiserror::Error)]
pub enum Problem {
    /// A WebAssembly component imports an interface of a package that no component, or several,
    /// export.
    #[error("`{component}` imports `{interface}`, which no one component exports")]
    Unrouted {
        /// The component.
        component: Name,
        /// The interface it imports.
        interface: String,
    },
    /// A component runs on a host the declaration does not state.
    #[error("`{component}` runs on `{host}`, which is no host")]
    UnknownHost {
        /// The component.
        component: Name,
        /// The host.
        host: Name,
    },
    /// A store host is not among the hosts the declaration states.
    #[error("store host `{0}` is no host")]
    UnknownStore(Name),
    /// An edge is not among the hosts the declaration states.
    #[error("edge `{0}` is no host")]
    UnknownEdge(Name),
    /// Two components, two hosts' modules, or a component and a host's modules serve one name.
    #[error("`{0}` is served twice")]
    NamedTwice(String),
    /// A component is granted a topic or a container the declaration does not state.
    #[error("`{component}` is granted `{topic}`, which is no topic")]
    UnknownTopic {
        /// The component.
        component: Name,
        /// The topic.
        topic: TopicName,
    },
    /// A component is granted to watch a topic, and does not export the handler it would be told
    /// the topic's events through.
    #[error("`{component}` is granted to {how} `{topic}`, and does not export its handler")]
    Unhandled {
        /// The component.
        component: Name,
        /// The topic.
        topic: TopicName,
        /// How it is granted the topic.
        how: Use,
    },
}

impl Declaration {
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
    /// Nobody else may.
    pub fn admits(&self, principal: &Principal, target: &str, interface: &str) -> bool {
        match principal {
            Principal::Operator => true,
            Principal::Component(placement) => {
                self.places(placement)
                    && self
                        .routes(&placement.component, interface)
                        .contains(&target)
            }
            Principal::Anonymous => false,
        }
    }

    /// Returns whether the component placed at `placement` is granted to use `topic` so.
    pub fn uses(&self, placement: &Placement, topic: &TopicName, how: Use) -> bool {
        self.places(placement)
            && self
                .components
                .get(placement.component.as_str())
                .is_some_and(|component| component.grants.uses(topic, how))
    }

    /// Returns whether `principal` is granted to use `topic` so: the operator every topic, a
    /// component as [`Declaration::uses`] states, nobody else none.
    pub fn grants(&self, principal: &Principal, topic: &TopicName, how: Use) -> bool {
        match principal {
            Principal::Operator => true,
            Principal::Component(placement) => self.uses(placement, topic, how),
            Principal::Anonymous => false,
        }
    }

    /// Returns the components that watch `topic`.
    pub fn watchers(&self, topic: &TopicName) -> Vec<&str> {
        self.using(topic, Use::Watch)
    }

    /// Returns the components granted to use `topic` so.
    fn using(&self, topic: &TopicName, how: Use) -> Vec<&str> {
        self.components
            .iter()
            .filter(|(_, component)| component.grants.uses(topic, how))
            .map(|(name, _)| name.as_str())
            .collect()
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

    /// Returns what keeps the declaration from being applied, in order.
    ///
    /// A WebAssembly component's import of a package's interface is routed to the one component
    /// that exports it. The kernel serves every other `wasi:` interface, and links
    /// `wasi:http/handler` by each request's name. A native component sends to the exporters of
    /// its imports by name, topic or resource, and may have none to send to.
    pub fn problems(&self) -> Vec<Problem> {
        let mut problems: Vec<Problem> = (self.logs.iter().chain(&self.objects))
            .filter(|store| !self.hosts.contains_key(*store))
            .map(|store| Problem::UnknownStore(store.clone()))
            .collect();
        problems.extend(
            self.edges
                .iter()
                .filter(|edge| !self.hosts.contains_key(*edge))
                .map(|edge| Problem::UnknownEdge(edge.clone())),
        );
        let mut served: BTreeSet<&str> = BTreeSet::new();
        let names = self
            .components
            .values()
            .flat_map(|component| &component.hostnames);
        let names = names.chain(self.hosts.values().flat_map(|host| host.hostnames.keys()));
        for name in names {
            if !served.insert(name) {
                problems.push(Problem::NamedTwice(name.clone()));
            }
        }
        for (name, component) in &self.components {
            let routed = |interface: &&String| {
                interface.starts_with("wasi:") || self.route(name.as_str(), interface).is_some()
            };
            if component.source != Source::Native {
                for interface in component.world.imports.iter().filter(|i| !routed(i)) {
                    problems.push(Problem::Unrouted {
                        component: name.clone(),
                        interface: interface.clone(),
                    });
                }
            }
            for host in component
                .hosts
                .iter()
                .filter(|host| !self.hosts.contains_key(*host))
            {
                problems.push(Problem::UnknownHost {
                    component: name.clone(),
                    host: host.clone(),
                });
            }
            let grants = &component.grants;
            let granted = grants.topics.keys().chain(grants.containers.keys());
            for topic in granted.filter(|topic| !self.topics.contains_key(*topic)) {
                problems.push(Problem::UnknownTopic {
                    component: name.clone(),
                    topic: topic.clone(),
                });
            }
            for (topic, uses) in &grants.topics {
                for &how in uses {
                    if how
                        .handler()
                        .is_some_and(|handler| !lists(&component.world.exports, handler))
                    {
                        problems.push(Problem::Unhandled {
                            component: name.clone(),
                            topic: topic.clone(),
                            how,
                        });
                    }
                }
            }
        }
        problems.sort();
        problems.dedup();
        problems
    }
}

/// Returns whether `interfaces` lists `interface`.
fn lists(interfaces: &[String], interface: &str) -> bool {
    interfaces.iter().any(|listed| listed == interface)
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use identity::Root;
    use proptest::prelude::*;

    use super::*;
    use crate::interface::{DNS, KEYVALUE_BATCH, KEYVALUE_STORE, MACHINE};

    const NOTES: TopicName = TopicName::from_static("app:notes@1");

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn component(hosts: &[&str], imports: &[&str], exports: &[&str]) -> Component {
        let interfaces = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
        Component {
            source: Source::Release,
            world: World {
                imports: interfaces(imports),
                exports: interfaces(exports),
            },
            hosts: hosts.iter().map(|&host| name(host)).collect(),
            hostnames: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    /// Returns the seed of the locket `home` under the root seed whose bytes are all `byte`.
    fn locket(byte: u8) -> Seed<Locket> {
        let root = Seed::<Root>::from_hex(&hex::encode([byte; 32])).expect("a seed");
        root.child(&name("home"))
    }

    fn host() -> Host {
        Host {
            id: locket(0).child(&name("exeter")).id(),
            platform: Platform::Aarch64Linux,
            system: None,
            machine: None,
            objects: None,
            hostnames: BTreeMap::new(),
        }
    }

    fn grant(component: &mut Component, topic: &TopicName, uses: &[Use]) {
        component
            .grants
            .topics
            .insert(topic.clone(), uses.iter().copied().collect());
    }

    fn native(hosts: &[&str], imports: &[&str], exports: &[&str]) -> Component {
        Component {
            source: Source::Native,
            ..component(hosts, imports, exports)
        }
    }

    /// Three hosts, two of them store hosts, with a log on each; a component that publishes a
    /// topic, one that watches it, and two providers of DNS beside the command.
    fn declaration() -> Declaration {
        let log = native(
            &["exeter", "york", "wells"],
            &[KEYVALUE_WATCHER],
            &[KEYVALUE_STORE, KEYVALUE_BATCH],
        );
        let mut notes = component(
            &["exeter"],
            &[
                KEYVALUE_STORE,
                KEYVALUE_BATCH,
                "wasi:clocks/monotonic-clock@0.3.2",
            ],
            &[],
        );
        grant(&mut notes, &NOTES, &[Use::Produce]);
        let mut board = component(&["york"], &[KEYVALUE_STORE], &[KEYVALUE_WATCHER]);
        grant(&mut board, &NOTES, &[Use::Read, Use::Watch]);
        let components = [
            ("log", log),
            ("notes", notes),
            ("board", board),
            ("cloudflare", component(&["exeter"], &[], &[DNS])),
            ("porkbun", component(&["exeter"], &[], &[DNS])),
            ("locket", native(&["exeter"], &[DNS], &[])),
        ];
        Declaration {
            locket: name("home"),
            serial: 1,
            hosts: ["exeter", "york", "wells"]
                .map(|host| (name(host), self::host()))
                .into(),
            logs: vec![name("exeter"), name("york")],
            objects: vec![name("exeter")],
            builders: Vec::new(),
            edges: vec![name("exeter")],
            components: components
                .into_iter()
                .map(|(component, c)| (name(component), c))
                .collect(),
            topics: [(NOTES, Retention::Forever)].into(),
        }
    }

    fn at(component: &str, host: &str) -> Placement {
        Placement {
            component: name(component),
            host: name(host),
        }
    }

    fn get<'a>(declaration: &'a mut Declaration, component: &str) -> &'a mut Component {
        declaration
            .components
            .get_mut(component)
            .expect("the component")
    }

    #[test]
    fn the_declaration_of_the_tests_has_no_problem() {
        assert_eq!(declaration().problems(), Vec::new());
        assert_eq!(declaration().logs(), ["exeter", "york"]);
        assert_eq!(declaration().objects(), ["exeter"]);
    }

    #[test]
    fn a_route_binds_an_import_to_the_one_component_that_exports_it() {
        let declaration = declaration();
        assert_eq!(declaration.route("notes", KEYVALUE_STORE), Some("log"));
        assert_eq!(declaration.route("log", KEYVALUE_WATCHER), Some("board"));
        assert_eq!(
            declaration.route("locket", DNS),
            None,
            "two components export it"
        );
        assert_eq!(
            declaration.route("board", KEYVALUE_BATCH),
            None,
            "not imported"
        );
    }

    #[test]
    fn a_request_from_another_host_is_admitted_exactly_where_the_route_exists() {
        let declaration = declaration();
        let component = |placement: Placement| Principal::Component(placement);
        assert!(declaration.admits(&component(at("notes", "exeter")), "log", KEYVALUE_STORE));
        assert!(declaration.admits(&component(at("board", "york")), "log", KEYVALUE_STORE));
        assert!(declaration.admits(&component(at("locket", "exeter")), "porkbun", DNS));
        assert!(!declaration.admits(&component(at("notes", "york")), "log", KEYVALUE_STORE));
        assert!(!declaration.admits(&component(at("notes", "exeter")), "board", KEYVALUE_STORE));
        assert!(!declaration.admits(&component(at("board", "york")), "log", KEYVALUE_BATCH));
        assert!(!declaration.admits(&component(at("notes", "exeter")), "porkbun", DNS));
        assert!(!declaration.admits(&Principal::Anonymous, "log", KEYVALUE_STORE));
    }

    #[test]
    fn the_operator_is_admitted_to_every_interface_of_every_component() {
        let declaration = declaration();
        assert!(declaration.admits(&Principal::Operator, "log", KEYVALUE_STORE));
        assert!(declaration.admits(&Principal::Operator, "porkbun", DNS));
        assert!(declaration.admits(&Principal::Operator, "board", KEYVALUE_BATCH));
    }

    #[test]
    fn a_component_uses_a_topic_only_as_its_grant_states() {
        let declaration = declaration();
        let other = TopicName::from_static("app:other@1");
        assert!(declaration.uses(&at("notes", "exeter"), &NOTES, Use::Produce));
        assert!(!declaration.uses(&at("notes", "exeter"), &NOTES, Use::Read));
        assert!(!declaration.uses(&at("notes", "york"), &NOTES, Use::Produce));
        assert!(declaration.uses(&at("board", "york"), &NOTES, Use::Watch));
        assert!(!declaration.uses(&at("board", "york"), &NOTES, Use::Produce));
        assert!(!declaration.uses(&at("board", "york"), &other, Use::Read));
        assert_eq!(declaration.watchers(&NOTES), ["board"]);
    }

    #[test]
    fn an_import_of_a_webassembly_component_no_one_component_exports_is_a_problem() {
        let mut declaration = declaration();
        let imports = &mut get(&mut declaration, "board").world.imports;
        imports.extend([
            MACHINE.into(),
            DNS.into(),
            "wasi:sockets/types@0.3.2".into(),
        ]);
        let unrouted = |interface: &str| Problem::Unrouted {
            component: name("board"),
            interface: interface.into(),
        };
        assert_eq!(declaration.problems(), [unrouted(DNS), unrouted(MACHINE)]);
    }

    #[test]
    fn an_import_of_a_native_component_is_no_problem_without_an_exporter() {
        let mut declaration = declaration();
        get(&mut declaration, "locket")
            .world
            .imports
            .push(MACHINE.into());
        declaration.components.remove("notes");
        declaration.topics.clear();
        let board = get(&mut declaration, "board");
        board.grants.topics.clear();
        board.world.exports.clear();
        assert_eq!(declaration.route("log", KEYVALUE_WATCHER), None);
        assert_eq!(declaration.problems(), Vec::new());
    }

    #[test]
    fn wasi_http_handler_is_no_problem_without_an_exporter() {
        let mut declaration = declaration();
        get(&mut declaration, "board")
            .world
            .imports
            .push(HTTP_HANDLER.into());
        assert_eq!(declaration.exporters(HTTP_HANDLER), Vec::<&str>::new());
        assert_eq!(declaration.problems(), Vec::new());
    }

    #[test]
    fn a_host_the_declaration_does_not_state_is_a_problem() {
        let mut declaration = declaration();
        get(&mut declaration, "board").hosts.push(name("bath"));
        assert_eq!(
            declaration.problems(),
            [Problem::UnknownHost {
                component: name("board"),
                host: name("bath")
            }]
        );
    }

    #[test]
    fn a_store_host_the_declaration_does_not_state_is_a_problem() {
        let mut declaration = declaration();
        declaration.logs.push(name("bath"));
        assert_eq!(
            declaration.problems(),
            [Problem::UnknownStore(name("bath"))]
        );
    }

    #[test]
    fn a_name_two_components_serve_is_a_problem() {
        let mut declaration = declaration();
        for component in ["notes", "board"] {
            get(&mut declaration, component)
                .hostnames
                .push("example.org".into());
        }
        assert_eq!(
            declaration.problems(),
            [Problem::NamedTwice("example.org".into())]
        );
        let mut declaration = self::declaration();
        get(&mut declaration, "notes")
            .hostnames
            .push("example.org".into());
        let york = declaration.hosts.get_mut("york").expect("york");
        york.hostnames
            .insert("example.org".into(), [(22, 2222)].into());
        assert_eq!(
            declaration.problems(),
            [Problem::NamedTwice("example.org".into())]
        );
    }

    #[test]
    fn a_name_of_a_host_s_network_is_delivered_to_its_proxy_there_from_an_edge_alone() {
        let mut declaration = declaration();
        let proxy = component(&["exeter", "york"], &[HTTP_HANDLER], &[HTTP_HANDLER]);
        declaration.components.insert(name("proxy"), proxy);
        let mut site = component(&["york"], &[], &[HTTP_HANDLER]);
        site.hostnames.push("example.org".into());
        declaration.components.insert(name("site"), site);
        let york = declaration.hosts.get_mut("york").expect("york");
        york.hostnames
            .insert("git.example.org".into(), [(22, 2222), (443, 8443)].into());
        assert_eq!(
            declaration.named("git.example.org", "exeter"),
            Some(at("proxy", "york"))
        );
        assert_eq!(
            declaration.named("example.org", "exeter"),
            Some(at("site", "york"))
        );
        assert_eq!(declaration.named("unknown.example.org", "exeter"), None);
        let from = |component: &str, host: &str| Principal::Component(at(component, host));
        assert!(declaration.admits_name(&from("proxy", "exeter"), "git.example.org"));
        assert!(!declaration.admits_name(&from("proxy", "york"), "git.example.org"));
        assert!(!declaration.admits_name(&from("notes", "exeter"), "git.example.org"));
        assert!(declaration.admits_name(&from("notes", "exeter"), "example.org"));
        assert_eq!(declaration.public(), [22, 443].into());
        assert_eq!(
            declaration.hosts[&name("york")].reached(),
            [2222, 8443].into()
        );
    }

    #[test]
    fn a_grant_on_a_topic_the_declaration_does_not_state_is_a_problem() {
        let mut declaration = declaration();
        let files = TopicName::from_static("app:files@1");
        get(&mut declaration, "board")
            .grants
            .containers
            .insert(files.clone(), Mode::Read);
        assert_eq!(
            declaration.problems(),
            [Problem::UnknownTopic {
                component: name("board"),
                topic: files
            }]
        );
    }

    #[test]
    fn watching_without_exporting_the_handler_is_a_problem() {
        let mut declaration = declaration();
        let notes = get(&mut declaration, "notes");
        grant(notes, &NOTES, &[Use::Produce, Use::Watch]);
        assert_eq!(
            declaration.problems(),
            [Problem::Unhandled {
                component: name("notes"),
                topic: NOTES,
                how: Use::Watch,
            }]
        );
    }

    fn built(name: &str, platform: Platform) -> Built {
        let path =
            |suffix: &str| nix::StorePath(format!("/nix/store/{}-{name}{suffix}", "0".repeat(32)));
        Built {
            path: path(""),
            derivation: nix::Derivation {
                path: path(".drv"),
                platform,
            },
        }
    }

    /// Returns the declaration of the tests with `york` and `wells` on another platform than
    /// `exeter`, the builders `wells`, `york` and `exeter` in that order, a system for each host,
    /// and `board` an app built on `york`'s platform.
    fn built_declaration() -> Declaration {
        let mut declaration = declaration();
        for (host, platform) in [
            ("exeter", Platform::Aarch64Linux),
            ("york", Platform::X86_64Linux),
            ("wells", Platform::X86_64Linux),
        ] {
            let held = declaration.hosts.get_mut(host).expect("the host");
            held.platform = platform;
            held.system = Some(built(host, platform));
        }
        declaration.builders = vec![name("wells"), name("york"), name("exeter")];
        get(&mut declaration, "board").source =
            Source::Store(built("board", Platform::X86_64Linux));
        declaration
    }

    // A request is served on its sender's host, else on a host of its sender's platform, else on
    // the component's first.
    #[test]
    fn a_request_is_served_on_a_host_of_its_sender_s_platform_first() {
        let mut declaration = built_declaration();
        get(&mut declaration, "board").hosts = vec![name("exeter"), name("wells")];
        assert_eq!(declaration.host("board", "wells"), Some("wells"));
        assert_eq!(declaration.host("board", "york"), Some("wells"));
        assert_eq!(declaration.host("notes", "york"), Some("exeter"));
        assert_eq!(declaration.host("board", "bath"), Some("exeter"));
        assert_eq!(declaration.host("none", "york"), None);
    }

    // A host holds its system and each app placed on it.
    #[test]
    fn a_host_holds_its_system_and_its_apps() {
        let declaration = built_declaration();
        let held = |host: &str| declaration.holds(host).cloned().collect::<Vec<_>>();
        assert_eq!(
            held("york"),
            [
                built("york", Platform::X86_64Linux),
                built("board", Platform::X86_64Linux)
            ]
        );
        assert_eq!(held("exeter"), [built("exeter", Platform::Aarch64Linux)]);
    }

    // The first builder of a platform makes everything of that platform; another makes none.
    #[test]
    fn the_first_builder_of_a_platform_builds_all_of_it() {
        let declaration = built_declaration();
        let builds = |host: &str| declaration.builds(host).count();
        assert_eq!(builds("wells"), 3);
        assert_eq!(builds("york"), 0);
        assert_eq!(builds("exeter"), 1);
    }

    #[test]
    fn each_word_is_written_and_parsed() {
        for platform in [
            Platform::Aarch64Linux,
            Platform::X86_64Linux,
            Platform::Aarch64Darwin,
        ] {
            assert_eq!(platform.to_string().parse(), Ok(platform));
        }
        for mode in [Mode::Read, Mode::Write] {
            assert_eq!(mode.to_string().parse(), Ok(mode));
        }
        for how in [Use::Produce, Use::Read, Use::Watch] {
            assert_eq!(how.to_string().parse(), Ok(how));
        }
        assert!("arm".parse::<Platform>().is_err());
        assert!("append".parse::<Mode>().is_err());
        assert!("serve".parse::<Use>().is_err());
    }

    // A value sealed to a host opens under its seed, for its component and setting alone.
    #[test]
    fn a_sealed_setting_opens_for_its_host_component_and_name() {
        let host = |host: &str| locket(7).child(&name(host));
        let sealed = Setting::seal(&host("one"), "secrets", "token", "re_123");
        let opened = Setting::open(&host("one"), "secrets", "token", &sealed);
        assert_eq!(opened.expect("it opens"), "re_123");
        assert!(Setting::open(&host("two"), "secrets", "token", &sealed).is_err());
        assert!(Setting::open(&host("one"), "cloudflare", "token", &sealed).is_err());
        assert!(Setting::open(&host("one"), "secrets", "key", &sealed).is_err());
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
            prop_assert!(matches!(moved.open(&id), Err(Error::Reject(_))));
            prop_assert!(matches!(signed.open(&other.id()), Err(Error::Reject(_))));
            let unprefixed = Signed {
                signature: seed.sign(&signed.declaration).to_bytes().to_vec(),
                ..signed.clone()
            };
            prop_assert!(matches!(unprefixed.open(&id), Err(Error::Reject(_))));
            let cut = Signed {
                signature: signed.signature[1..].to_vec(),
                ..signed
            };
            prop_assert!(matches!(cut.open(&id), Err(Error::Reject(_))));
        }
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Signed f080ca28107b4521
            Declaration 7fbbc79176a4b3d6
            Host 984af3fb9c0d5e4e
            Platform 91d79741f9eda383
            Machine b8be30b0b91c6c78
            Component cdea5fca4ffb7697
            Source 34d66e49ac0b9c37
            World 8f906a1f47187c91
            Setting 7abaeaeaa71feb77
            Grants bc2d1888c976b182
            Mode 1d104b3630824737
            Sockets f3b0631554cecc95
            Use 0cb41a13f2146c8d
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
            Use,
        ));
    }
}
