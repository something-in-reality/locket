//! `locket:declaration@1`: the whole system as stated, signed by the locket's key.
//!
//! A [`Declaration`] is `locket.toml` and the worlds, evaluated and built: every host, every
//! component, every topic, and what each component may reach. The `locket` command publishes it
//! as [`Signed`]; every kernel applies the newest whose signature the locket's key made and whose
//! serial is above the one it holds. Signing is `identity`'s; [`Signed::open`] opens it against
//! the locket's id, [`LocketId`].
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

use iroh_base::EndpointId;
use postcard_schema::Schema;
use postcard_schema::schema::NamedType;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, IfIsHumanReadable, serde_as};

use crate::blob::Object;
use crate::interface::{HTTP_HANDLER, KEYVALUE_WATCHER, MESSAGING_INCOMING_HANDLER};
use crate::{Error, Event, Keep, Name, Placement, Principal, Result, Topic, nix};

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
    /// Returns the message the locket's key signs for the declaration whose encoding is
    /// `declaration`: a prefix that the key signs nothing else under, then the encoding.
    pub fn message(declaration: &[u8]) -> Vec<u8> {
        [SIGNED, declaration].concat()
    }

    /// Returns the declaration it holds, where the key whose id is `locket` signed it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the signature is not that key's over the
    /// [`message`](Signed::message) of the encoding, or the encoding is no declaration.
    pub fn open(&self, locket: &LocketId) -> Result<Declaration> {
        let unsigned = || Error::Reject("the declaration is not signed by the locket's key".into());
        let signature = <[u8; 64]>::try_from(self.signature.as_slice()).map_err(|_| unsigned())?;
        let signature = iroh_base::Signature::from_bytes(&signature);
        let message = Signed::message(&self.declaration);
        locket
            .0
            .verify(&message, &signature)
            .map_err(|_| unsigned())?;
        crate::decode(&self.declaration)
    }
}

/// The locket's id: the public half of the key its declarations are signed with.
///
/// It is written and parsed as the key's 64 hexadecimal digits, as the setting
/// [`LOCKET_ID`](crate::setting::LOCKET_ID) holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocketId(EndpointId);

impl From<EndpointId> for LocketId {
    fn from(key: EndpointId) -> LocketId {
        LocketId(key)
    }
}

impl fmt::Display for LocketId {
    /// Writes the key's 64 hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for LocketId {
    type Err = Error;

    /// Parses the key as [`Display`](fmt::Display) writes it.
    fn from_str(s: &str) -> Result<LocketId> {
        s.parse()
            .map(LocketId)
            .map_err(|_| Error::Reject(format!("invalid locket id `{s}`")))
    }
}

impl Event for Signed {
    const TOPIC: Topic = Topic::from_static("locket:declaration@1");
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
    /// The store hosts, which keep the log and the blobs it names, in order: the first leads.
    pub stores: Vec<Name>,
    /// Each component, by name.
    pub components: BTreeMap<Name, Component>,
    /// Each topic, and what it keeps. A container is a topic.
    pub topics: BTreeMap<Topic, Keep>,
    /// The component whose tokens name people, and the keys it signs with.
    pub issuer: Option<Issuer>,
}

/// The component whose tokens name people, and the keys it signs with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Issuer {
    /// The component.
    pub component: Name,
    /// The public keys of its tokens: one for each host it runs on.
    pub keys: Vec<[u8; 32]>,
}

/// A machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Host {
    /// Who it is on the wire: the public half of its endpoint's key, which the key derives.
    pub id: HostId,
    /// What it runs on.
    pub platform: Platform,
    /// The system its modules evaluate to, which the cache holds and `nixos` or `nix-darwin`
    /// switches it to. `None` for a host that runs its image as it is: one with no modules, or
    /// whose system is not built yet.
    pub system: Option<nix::StorePath>,
    /// What makes the machine. `None` for a machine that exists.
    pub machine: Option<Machine>,
}

/// A host's id: the endpoint id its kernel binds on the wire.
///
/// Its postcard is the endpoint key's 32 bytes, and decoding refuses bytes that are no ed25519
/// public key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HostId(EndpointId);

impl From<EndpointId> for HostId {
    fn from(id: EndpointId) -> HostId {
        HostId(id)
    }
}

impl From<HostId> for EndpointId {
    fn from(id: HostId) -> EndpointId {
        id.0
    }
}

impl Schema for HostId {
    /// 32 bytes': the endpoint key's.
    const SCHEMA: &'static NamedType = <[u8; 32]>::SCHEMA;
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

/// What makes a host's machine: a component that exports `locket:machine/provider`, and the
/// settings it makes the machine by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Machine {
    /// The component: `google-cloud`, `hypervisor`.
    pub provider: Name,
    /// The provider's settings for the machine, as `locket.toml` states them.
    pub settings: BTreeMap<String, String>,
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
    /// The DNS names it serves through `reverse-proxy`.
    pub names: Vec<String>,
    /// Who may open those names.
    pub access: Vec<Access>,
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
}

/// What a component runs as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Source {
    /// WebAssembly, as the blob named.
    Blob(Object),
    /// Native code linked into the kernel, named in [`native`](crate::native).
    Native,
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

/// Who may open a component's names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Access {
    /// Anyone.
    Public,
    /// The person at this address: `alice@example.org`.
    Address(String),
    /// Every person at an address of this domain: `example.org`.
    Domain(String),
}

impl Access {
    /// Returns whether the access lists the person at `address`, by the address or its domain.
    /// [`Access::Public`] lists no one.
    fn lists(&self, address: &str) -> bool {
        match self {
            Access::Public => false,
            Access::Address(listed) => listed == address,
            Access::Domain(domain) => address.rsplit_once('@').is_some_and(|(_, of)| of == domain),
        }
    }
}

impl fmt::Display for Access {
    /// Writes the access as `locket.toml` states it: `public`, `alice@example.org`, or `@` and a
    /// domain, `@example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Access::Public => f.write_str("public"),
            Access::Address(address) => f.write_str(address),
            Access::Domain(domain) => write!(f, "@{domain}"),
        }
    }
}

impl FromStr for Access {
    type Err = Error;

    /// Parses the access as [`Display`](fmt::Display) writes it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] for text that is not `public`, an address, or `@` and a domain.
    fn from_str(text: &str) -> Result<Access> {
        let access = match text.split_once('@') {
            None => (text == "public").then_some(Access::Public),
            Some((_, "")) => None,
            Some(("", domain)) => Some(Access::Domain(domain.to_owned())),
            Some(_) => Some(Access::Address(text.to_owned())),
        };
        access.ok_or_else(|| {
            Error::Reject(format!(
                "expected `public`, an address, or `@` and a domain, found `{text}`"
            ))
        })
    }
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
    /// `locket:keyvalue` and `locket:messaging`: the topics it uses, and how.
    #[serde_as(as = "BTreeMap<_, BTreeSet<IfIsHumanReadable<DisplayFromStr>>>")]
    pub topics: BTreeMap<Topic, BTreeSet<Use>>,
    /// `locket:blobstore`: the containers it reads or writes.
    #[serde_as(as = "BTreeMap<_, IfIsHumanReadable<DisplayFromStr>>")]
    pub containers: BTreeMap<Topic, Mode>,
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
            topics: BTreeMap::new(),
            containers: BTreeMap::new(),
        }
    }
}

impl<P> Grants<P> {
    /// Returns whether the grants let the component use `topic` so. A container is a topic: one
    /// it reads it may read, and one it writes it may read and produce.
    pub fn uses(&self, topic: &Topic, how: Use) -> bool {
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
}

impl<P> Default for Sockets<P> {
    /// Returns the sockets of nothing.
    fn default() -> Sockets<P> {
        Sockets {
            listen: Vec::new(),
            loopback: Vec::new(),
            connect: Vec::new(),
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
    /// It is handed each event once, through its export `locket:messaging/incoming-handler`.
    Consume,
}

impl Use {
    /// Returns the export a component that uses a topic so is told its events through, where it
    /// is told them.
    const fn handler(self) -> Option<&'static str> {
        match self {
            Use::Produce | Use::Read => None,
            Use::Watch => Some(KEYVALUE_WATCHER),
            Use::Consume => Some(MESSAGING_INCOMING_HANDLER),
        }
    }
}

impl fmt::Display for Use {
    /// Writes the use as a verb: `produce`, `read`, `watch`, `consume`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Use::Produce => "produce",
            Use::Read => "read",
            Use::Watch => "watch",
            Use::Consume => "consume",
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
        [Use::Produce, Use::Read, Use::Watch, Use::Consume]
            .into_iter()
            .find(|how| how.to_string() == text)
            .ok_or_else(|| {
                Error::Reject(format!(
                    "expected `produce`, `read`, `watch` or `consume`, found `{text}`"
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
    /// Two components serve one name.
    #[error("two components serve `{0}`")]
    NamedTwice(String),
    /// A component is granted a topic or a container the declaration does not state.
    #[error("`{component}` is granted `{topic}`, which is no topic")]
    UnknownTopic {
        /// The component.
        component: Name,
        /// The topic.
        topic: Topic,
    },
    /// A component is granted to watch or consume a topic, and does not export the handler it
    /// would be told the topic's events through.
    #[error("`{component}` is granted to {how} `{topic}`, and does not export its handler")]
    Unhandled {
        /// The component.
        component: Name,
        /// The topic.
        topic: Topic,
        /// How it is granted the topic.
        how: Use,
    },
    /// Two components consume one topic.
    #[error("two components consume `{0}`")]
    ConsumedTwice(Topic),
}

impl Declaration {
    /// Returns the blobs of its components' WebAssembly.
    pub fn blobs(&self) -> Vec<Object> {
        let blob = |component: &Component| match component.source {
            Source::Blob(object) => Some(object),
            Source::Native => None,
        };
        self.components.values().filter_map(blob).collect()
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

    /// Returns the host that serves a request for `component` sent from `from`: `from` itself
    /// where the component runs there, or else the first of its hosts.
    ///
    /// Returns `None` for a component no host runs.
    pub fn host<'a>(&'a self, component: &str, from: &'a str) -> Option<&'a str> {
        let component = self.components.get(component)?;
        if component.runs_on(from) {
            return Some(from);
        }
        component.hosts.first().map(Name::as_str)
    }

    /// Returns whether the declaration places `placement`'s component on its host.
    pub fn places(&self, placement: &Placement) -> bool {
        self.components
            .get(placement.component.as_str())
            .is_some_and(|component| component.runs_on(&placement.host))
    }

    /// Returns whether `principal` may send a request of `interface` to the component `target`.
    ///
    /// A component may, where the declaration places it, its world imports `interface`, and
    /// `target` exports it: where a route binds its import to `target`. Nobody else may: a
    /// person reaches a component only through its names.
    pub fn admits(&self, principal: &Principal, target: &str, interface: &str) -> bool {
        principal.placement().is_some_and(|placement| {
            self.places(placement)
                && self
                    .routes(&placement.component, interface)
                    .contains(&target)
        })
    }

    /// Returns whether the component placed at `placement` is granted to use `topic` so.
    pub fn uses(&self, placement: &Placement, topic: &Topic, how: Use) -> bool {
        self.places(placement)
            && self
                .components
                .get(placement.component.as_str())
                .is_some_and(|component| component.grants.uses(topic, how))
    }

    /// Returns the components that consume `topic`.
    pub fn consumers(&self, topic: &Topic) -> Vec<&str> {
        self.using(topic, Use::Consume)
    }

    /// Returns the components that watch `topic`.
    pub fn watchers(&self, topic: &Topic) -> Vec<&str> {
        self.using(topic, Use::Watch)
    }

    /// Returns the components granted to use `topic` so.
    fn using(&self, topic: &Topic, how: Use) -> Vec<&str> {
        self.components
            .iter()
            .filter(|(_, component)| component.grants.uses(topic, how))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Returns every container a component is granted.
    pub fn containers(&self) -> BTreeSet<&Topic> {
        self.components
            .values()
            .flat_map(|component| component.grants.containers.keys())
            .collect()
    }

    /// Returns the component that serves the DNS name `name`.
    pub fn named(&self, name: &str) -> Option<&str> {
        self.components
            .iter()
            .find(|(_, component)| component.names.iter().any(|served| served == name))
            .map(|(component, _)| component.as_str())
    }

    /// Returns whether `principal` may open the names of `component`.
    pub fn opens(&self, principal: &Principal, component: &str) -> bool {
        let Some(component) = self.components.get(component) else {
            return false;
        };
        let person = principal.person();
        component.access.iter().any(|access| {
            *access == Access::Public || person.is_some_and(|person| access.lists(person))
        })
    }

    /// Returns whether some component's access lists the person at `address`, by the address
    /// or its domain. [`Access::Public`] lists no one.
    pub fn lists(&self, address: &str) -> bool {
        let mut access = self
            .components
            .values()
            .flat_map(|component| &component.access);
        access.any(|access| access.lists(address))
    }

    /// Returns the hosts of the components whose world imports `wasi:http/handler`: the hosts
    /// the locket's names point at.
    pub fn edge(&self) -> Vec<&str> {
        let mut hosts: Vec<&str> = self
            .components
            .values()
            .filter(|component| lists(&component.world.imports, HTTP_HANDLER))
            .flat_map(|component| component.hosts.iter().map(Name::as_str))
            .collect();
        hosts.sort_unstable();
        hosts.dedup();
        hosts
    }

    /// Returns the store hosts, the first leading.
    pub fn stores(&self) -> Vec<&str> {
        self.stores.iter().map(Name::as_str).collect()
    }

    /// Returns what keeps the declaration from being applied, in order.
    ///
    /// A WebAssembly component's import of a package's interface is routed to the one component
    /// that exports it. The kernel serves every other `wasi:` interface, and links
    /// `wasi:http/handler` by each request's name. A native component sends to the exporters of
    /// its imports by name, topic or resource, and may have none to send to.
    pub fn problems(&self) -> Vec<Problem> {
        let mut problems: Vec<Problem> = self
            .stores
            .iter()
            .filter(|store| !self.hosts.contains_key(*store))
            .map(|store| Problem::UnknownStore(store.clone()))
            .collect();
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
            for served in &component.names {
                if self.named(served) != Some(name.as_str()) {
                    problems.push(Problem::NamedTwice(served.clone()));
                }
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
                if self.consumers(topic).len() > 1 {
                    problems.push(Problem::ConsumedTwice(topic.clone()));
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
    use iroh_base::SecretKey;

    use super::*;
    use crate::Hash;
    use crate::interface::{DNS, KEYVALUE_STORE, MACHINE, MESSAGING_PRODUCER};

    const NOTES: Topic = Topic::from_static("app:notes@1");

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn component(hosts: &[&str], imports: &[&str], exports: &[&str]) -> Component {
        let interfaces = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
        Component {
            source: Source::Blob(Object {
                hash: Hash([0; 32]),
                size: 0,
            }),
            world: World {
                imports: interfaces(imports),
                exports: interfaces(exports),
            },
            hosts: hosts.iter().map(|&host| name(host)).collect(),
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    fn host() -> Host {
        Host {
            id: SecretKey::from_bytes(&[0; 32]).public().into(),
            platform: Platform::Aarch64Linux,
            system: None,
            machine: None,
        }
    }

    fn grant(component: &mut Component, topic: &Topic, uses: &[Use]) {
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

    /// Three hosts, two of them store hosts, with a log on each; a component that publishes and
    /// consumes a topic, one that watches it, and two providers of DNS beside the command.
    fn declaration() -> Declaration {
        let log = native(
            &["exeter", "york", "wells"],
            &[KEYVALUE_WATCHER, MESSAGING_INCOMING_HANDLER],
            &[KEYVALUE_STORE, MESSAGING_PRODUCER],
        );
        let mut notes = component(
            &["exeter"],
            &[
                KEYVALUE_STORE,
                MESSAGING_PRODUCER,
                "wasi:clocks/monotonic-clock@0.3.2",
            ],
            &[MESSAGING_INCOMING_HANDLER],
        );
        grant(&mut notes, &NOTES, &[Use::Produce, Use::Consume]);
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
            stores: vec![name("exeter"), name("york")],
            components: components
                .into_iter()
                .map(|(component, c)| (name(component), c))
                .collect(),
            topics: [(NOTES, Keep::Every)].into(),
            issuer: None,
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
        assert_eq!(declaration().stores(), ["exeter", "york"]);
    }

    #[test]
    fn a_route_binds_an_import_to_the_one_component_that_exports_it() {
        let declaration = declaration();
        assert_eq!(declaration.route("notes", KEYVALUE_STORE), Some("log"));
        assert_eq!(
            declaration.route("log", MESSAGING_INCOMING_HANDLER),
            Some("notes")
        );
        assert_eq!(
            declaration.route("locket", DNS),
            None,
            "two components export it"
        );
        assert_eq!(
            declaration.route("board", MESSAGING_PRODUCER),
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
        assert!(!declaration.admits(&component(at("board", "york")), "log", MESSAGING_PRODUCER));
        assert!(!declaration.admits(&component(at("notes", "exeter")), "porkbun", DNS));
        let person = Principal::Person("alice@example.org".into());
        assert!(!declaration.admits(&person, "log", KEYVALUE_STORE));
        assert!(!declaration.admits(&Principal::Anonymous, "log", KEYVALUE_STORE));
    }

    #[test]
    fn a_component_uses_a_topic_only_as_its_grant_states() {
        let declaration = declaration();
        let other = Topic::from_static("app:other@1");
        assert!(declaration.uses(&at("notes", "exeter"), &NOTES, Use::Produce));
        assert!(declaration.uses(&at("notes", "exeter"), &NOTES, Use::Consume));
        assert!(!declaration.uses(&at("notes", "exeter"), &NOTES, Use::Read));
        assert!(!declaration.uses(&at("notes", "york"), &NOTES, Use::Produce));
        assert!(declaration.uses(&at("board", "york"), &NOTES, Use::Watch));
        assert!(!declaration.uses(&at("board", "york"), &NOTES, Use::Produce));
        assert!(!declaration.uses(&at("board", "york"), &other, Use::Read));
        assert_eq!(declaration.consumers(&NOTES), ["notes"]);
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
        get(&mut declaration, "board").grants.topics.clear();
        assert_eq!(declaration.route("log", MESSAGING_INCOMING_HANDLER), None);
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
        declaration.stores.push(name("bath"));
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
                .names
                .push("example.org".into());
        }
        assert_eq!(
            declaration.problems(),
            [Problem::NamedTwice("example.org".into())]
        );
    }

    #[test]
    fn a_grant_on_a_topic_the_declaration_does_not_state_is_a_problem() {
        let mut declaration = declaration();
        let files = Topic::from_static("app:files@1");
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
    fn watching_or_consuming_without_exporting_the_handler_is_a_problem() {
        let other = Topic::from_static("app:other@1");
        let mut declaration = declaration();
        declaration.topics.insert(other.clone(), Keep::Newest);
        let notes = get(&mut declaration, "notes");
        grant(notes, &NOTES, &[Use::Produce, Use::Consume, Use::Watch]);
        grant(get(&mut declaration, "board"), &other, &[Use::Consume]);
        let unhandled = |component: &str, topic: &Topic, how| Problem::Unhandled {
            component: name(component),
            topic: topic.clone(),
            how,
        };
        assert_eq!(
            declaration.problems(),
            [
                unhandled("board", &other, Use::Consume),
                unhandled("notes", &NOTES, Use::Watch)
            ]
        );
    }

    #[test]
    fn a_topic_two_components_consume_is_a_problem() {
        let mut declaration = declaration();
        let board = get(&mut declaration, "board");
        board.world.exports.push(MESSAGING_INCOMING_HANDLER.into());
        grant(board, &NOTES, &[Use::Read, Use::Watch, Use::Consume]);
        assert_eq!(declaration.problems(), [Problem::ConsumedTwice(NOTES)]);
    }

    #[test]
    fn a_person_is_listed_by_an_access_of_their_address_or_its_domain_and_opens_what_lists_them() {
        let mut declaration = declaration();
        get(&mut declaration, "notes").access = vec![Access::Address("alice@example.org".into())];
        get(&mut declaration, "board").access =
            vec![Access::Public, Access::Domain("example.net".into())];
        assert!(declaration.lists("alice@example.org"));
        assert!(declaration.lists("carol@example.net"));
        assert!(!declaration.lists("bob@example.org"), "public lists no one");
        assert!(!declaration.lists("carol@sub.example.net"));
        let person = |address: &str| Principal::Person(address.into());
        assert!(declaration.opens(&person("alice@example.org"), "notes"));
        assert!(!declaration.opens(&person("bob@example.org"), "notes"));
        assert!(!declaration.opens(&Principal::Anonymous, "notes"));
        assert!(declaration.opens(&Principal::Anonymous, "board"));
        assert!(declaration.opens(&person("bob@example.org"), "board"));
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
        for how in [Use::Produce, Use::Read, Use::Watch, Use::Consume] {
            assert_eq!(how.to_string().parse(), Ok(how));
        }
        let access = [
            Access::Public,
            Access::Address("alice@example.org".into()),
            Access::Domain("example.org".into()),
        ];
        for access in access {
            assert_eq!(access.to_string().parse(), Ok(access));
        }
        assert!("arm".parse::<Platform>().is_err());
        assert!("append".parse::<Mode>().is_err());
        assert!("serve".parse::<Use>().is_err());
        for refused in ["anyone", "alice@"] {
            assert!(refused.parse::<Access>().is_err(), "{refused}");
        }
    }

    // A host's id is its endpoint key's 32 bytes, and bytes that are no key do not decode.
    #[test]
    fn a_host_id_is_an_endpoint_key() {
        let id = host().id;
        let bytes = crate::encode(&id);
        assert_eq!(bytes, crate::encode(EndpointId::from(id).as_bytes()));
        assert_eq!(crate::decode::<HostId>(&bytes), Ok(id));
        let off_curve = (0..=u8::MAX)
            .map(|byte| {
                let mut bytes = [0; 32];
                bytes[0] = byte;
                bytes
            })
            .find(|bytes| EndpointId::from_bytes(bytes).is_err())
            .expect("bytes that are no ed25519 public key");
        assert!(crate::decode::<HostId>(&crate::encode(&off_curve)).is_err());
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Signed f080ca28107b4521
            Declaration 6ab34ddf30e4392a
            Issuer 6e2903299fa60fd6
            Host a075cb08dcc2dd09
            Platform 91d79741f9eda383
            Machine 0ecc51d4445973ab
            Component 2f4924d2a8fe9de3
            Source 096cf8ae1557bbd5
            World 8f906a1f47187c91
            Access bc5598ec4b149443
            Setting 7abaeaeaa71feb77
            Grants 9d3c554baae8e0d0
            Mode 1d104b3630824737
            Sockets 56941f94583d8b23
            Use 256b50f9fb9645b3
        "#]]
        .assert_eq(&schemas!(
            Signed,
            Declaration,
            Issuer,
            Host,
            Platform,
            Machine,
            Component,
            Source,
            World,
            Access,
            Setting,
            Grants,
            Mode,
            Sockets,
            Use,
        ));
    }
}
