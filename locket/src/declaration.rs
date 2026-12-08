//! `locket:declaration@1`: the whole system as stated, signed by the locket's key.
//!
//! A [`Declaration`] is `locket.toml` and the worlds, evaluated and built: every host, every
//! component, every topic, and what each component may reach. The `locket` command publishes it
//! as [`Signed`]; every kernel applies the newest whose signature the locket's key made and whose
//! serial is above the one it holds. Signing and verifying are `identity`'s.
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

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::blob::Object;
use crate::interface::{HTTP_HANDLER, KEYVALUE_WATCHER, MESSAGING_INCOMING_HANDLER};
use crate::{Event, Placement, Principal, nix};

/// The declaration as published: its encoding, and the locket's key's signature of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Signed {
    /// The encoding of the [`Declaration`].
    pub declaration: Vec<u8>,
    /// The locket's key's signature of `declaration`.
    pub signature: Vec<u8>,
}

impl Event for Signed {
    const TOPIC: &'static str = "locket:declaration@1";
    type Key = ();

    fn key(&self) {}
}

/// The whole system as stated: hosts, components, topics, and through the components' worlds the
/// routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declaration {
    /// The locket's name.
    pub locket: String,
    /// One more than the declaration it replaces.
    pub serial: u64,
    /// Each host, by name.
    pub hosts: BTreeMap<String, Host>,
    /// The store hosts, which keep the log and the blobs it names, in order: the first leads.
    pub stores: Vec<String>,
    /// Each component, by name.
    pub components: BTreeMap<String, Component>,
    /// Each topic, by name, and what it keeps. A container is a topic.
    pub topics: BTreeMap<String, Keep>,
    /// The component whose tokens name people, and the keys it signs with.
    pub issuer: Option<Issuer>,
}

/// The component whose tokens name people, and the keys it signs with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Issuer {
    /// The component.
    pub component: String,
    /// The public keys of its tokens: one for each host it runs on.
    pub keys: Vec<[u8; 32]>,
}

/// A machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Host {
    /// The public half of its endpoint's key, which the key derives: who it is on the wire.
    pub id: [u8; 32],
    /// What it runs on.
    pub platform: Platform,
    /// The system its modules evaluate to, which the cache holds and `nixos` or `nix-darwin`
    /// switches it to. `None` for a host that runs its image as it is: one with no modules, or
    /// whose system is not built yet.
    pub system: Option<nix::StorePath>,
    /// What makes the machine. `None` for a machine that exists.
    pub machine: Option<Machine>,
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

/// What makes a host's machine: a component that exports `locket:machine/provider`, and the
/// settings it makes the machine by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Machine {
    /// The component: `google-cloud`, `hypervisor`.
    pub provider: String,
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
    pub hosts: Vec<String>,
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

/// A setting of a component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Setting {
    /// A value.
    Value(String),
    /// A secret, sealed to each host the component runs on, by the host's name: the encoding of
    /// `identity::Sealed`, under the host's seed, with the component's name and the setting's as
    /// its two parts of associated data.
    Sealed(BTreeMap<String, Vec<u8>>),
}

/// What a component's imports reach. An import with no grant reaches nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Grants {
    /// `wasi:filesystem`: paths of the host, each read or written.
    pub filesystem: BTreeMap<String, Mode>,
    /// `wasi:filesystem`: a directory of the component's own, at `/state`, which its host keeps.
    pub state: bool,
    /// `wasi:sockets`.
    pub sockets: Sockets,
    /// `wasi:http/client`: the hosts it sends requests to.
    pub http: Vec<String>,
    /// `locket:proc`: the programs it runs, by name.
    pub proc: Vec<String>,
    /// The key its host derives for it, which it reads as the setting `key`.
    pub key: bool,
    /// `locket:keyvalue` and `locket:messaging`: the topics it uses, and how.
    pub topics: BTreeMap<String, BTreeSet<Use>>,
    /// `locket:blobstore`: the containers it reads or writes.
    pub containers: BTreeMap<String, Mode>,
}

impl Grants {
    /// Returns whether the grants let the component use `topic` so. A container is a topic: one
    /// it reads it may read, and one it writes it may read and produce.
    fn uses(&self, topic: &str, how: Use) -> bool {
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

/// What `wasi:sockets` reaches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Sockets {
    /// The TCP ports it listens on for any address: each derives a rule of its hosts' firewalls.
    pub listen: Vec<u16>,
    /// The TCP ports it listens on for the loopback address alone: none derives a firewall rule.
    pub loopback: Vec<u16>,
    /// The addresses it connects to, each `host:port`.
    pub connect: Vec<String>,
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

/// What a topic keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Keep {
    /// Every event.
    Every,
    /// The newest event of each key.
    Newest,
    /// The events of the period, in seconds.
    Period(u64),
}

/// What keeps a declaration from being applied.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, thiserror::Error)]
pub enum Problem {
    /// A WebAssembly component imports an interface of a package that no component, or several,
    /// export.
    #[error("`{component}` imports `{interface}`, which no one component exports")]
    Unrouted {
        /// The component.
        component: String,
        /// The interface it imports.
        interface: String,
    },
    /// A component runs on a host the declaration does not state.
    #[error("`{component}` runs on `{host}`, which is no host")]
    UnknownHost {
        /// The component.
        component: String,
        /// The host.
        host: String,
    },
    /// A store host is not among the hosts the declaration states.
    #[error("store host `{0}` is no host")]
    UnknownStore(String),
    /// Two components serve one name.
    #[error("two components serve `{0}`")]
    NamedTwice(String),
    /// A component is granted a topic or a container the declaration does not state.
    #[error("`{component}` is granted `{topic}`, which is no topic")]
    UnknownTopic {
        /// The component.
        component: String,
        /// The topic.
        topic: String,
    },
    /// A component is granted to watch or consume a topic, and does not export the handler it
    /// would be told the topic's events through.
    #[error("`{component}` is granted to {how} `{topic}`, and does not export its handler")]
    Unhandled {
        /// The component.
        component: String,
        /// The topic.
        topic: String,
        /// How it is granted the topic.
        how: Use,
    },
    /// Two components consume one topic.
    #[error("two components consume `{0}`")]
    ConsumedTwice(String),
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
        let hosts = &self.components.get(component)?.hosts;
        if hosts.iter().any(|host| host == from) {
            return Some(from);
        }
        hosts.first().map(String::as_str)
    }

    /// Returns whether the declaration places `placement`'s component on its host.
    pub fn places(&self, placement: &Placement) -> bool {
        self.components
            .get(&placement.component)
            .is_some_and(|component| component.hosts.contains(&placement.host))
    }

    /// Returns whether `principal` may send a request of `interface` to the component `target`.
    ///
    /// A component may, where the declaration places it, its world imports `interface`, and
    /// `target` exports it: where a route binds its import to `target`. Nobody else may: a
    /// person reaches a component only through its names.
    pub fn admits(&self, principal: &Principal, target: &str, interface: &str) -> bool {
        let Principal::Component(placement) = principal else {
            return false;
        };
        self.places(placement)
            && self
                .routes(&placement.component, interface)
                .contains(&target)
    }

    /// Returns whether the component placed at `placement` is granted to use `topic` so.
    pub fn uses(&self, placement: &Placement, topic: &str, how: Use) -> bool {
        self.places(placement)
            && self
                .components
                .get(&placement.component)
                .is_some_and(|component| component.grants.uses(topic, how))
    }

    /// Returns the components that consume `topic`.
    pub fn consumers(&self, topic: &str) -> Vec<&str> {
        self.using(topic, Use::Consume)
    }

    /// Returns the components that watch `topic`.
    pub fn watchers(&self, topic: &str) -> Vec<&str> {
        self.using(topic, Use::Watch)
    }

    /// Returns the components granted to use `topic` so.
    fn using(&self, topic: &str, how: Use) -> Vec<&str> {
        self.components
            .iter()
            .filter(|(_, component)| component.grants.uses(topic, how))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Returns every container a component is granted.
    pub fn containers(&self) -> BTreeSet<&str> {
        self.components
            .values()
            .flat_map(|component| component.grants.containers.keys().map(String::as_str))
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
        let person = match principal {
            Principal::Person(person) => Some(person),
            Principal::Component(_) | Principal::Anonymous => None,
        };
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
            .flat_map(|component| component.hosts.iter().map(String::as_str))
            .collect();
        hosts.sort_unstable();
        hosts.dedup();
        hosts
    }

    /// Returns the store hosts, the first leading.
    pub fn stores(&self) -> Vec<&str> {
        self.stores.iter().map(String::as_str).collect()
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
                interface.starts_with("wasi:") || self.route(name, interface).is_some()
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
                if self.named(served) != Some(name) {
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

    use super::*;
    use crate::Hash;
    use crate::interface::{DNS, KEYVALUE_STORE, MACHINE, MESSAGING_PRODUCER};

    const NOTES: &str = "app:notes@1";

    fn component(hosts: &[&str], imports: &[&str], exports: &[&str]) -> Component {
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
        Component {
            source: Source::Blob(Object {
                hash: Hash([0; 32]),
                size: 0,
            }),
            world: World {
                imports: names(imports),
                exports: names(exports),
            },
            hosts: names(hosts),
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    fn host() -> Host {
        Host {
            id: [0; 32],
            platform: Platform::Aarch64Linux,
            system: None,
            machine: None,
        }
    }

    fn grant(component: &mut Component, topic: &str, uses: &[Use]) {
        component
            .grants
            .topics
            .insert(topic.into(), uses.iter().copied().collect());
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
        grant(&mut notes, NOTES, &[Use::Produce, Use::Consume]);
        let mut board = component(&["york"], &[KEYVALUE_STORE], &[KEYVALUE_WATCHER]);
        grant(&mut board, NOTES, &[Use::Read, Use::Watch]);
        let components = [
            ("log", log),
            ("notes", notes),
            ("board", board),
            ("cloudflare", component(&["exeter"], &[], &[DNS])),
            ("porkbun", component(&["exeter"], &[], &[DNS])),
            ("locket", native(&["exeter"], &[DNS], &[])),
        ];
        Declaration {
            locket: "home".into(),
            serial: 1,
            hosts: ["exeter", "york", "wells"]
                .map(|name| (name.to_owned(), host()))
                .into(),
            stores: vec!["exeter".into(), "york".into()],
            components: components
                .into_iter()
                .map(|(name, c)| (name.into(), c))
                .collect(),
            topics: [(NOTES.into(), Keep::Every)].into(),
            issuer: None,
        }
    }

    fn at(component: &str, host: &str) -> Placement {
        Placement {
            component: component.into(),
            host: host.into(),
        }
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
        assert!(declaration.uses(&at("notes", "exeter"), NOTES, Use::Produce));
        assert!(declaration.uses(&at("notes", "exeter"), NOTES, Use::Consume));
        assert!(!declaration.uses(&at("notes", "exeter"), NOTES, Use::Read));
        assert!(!declaration.uses(&at("notes", "york"), NOTES, Use::Produce));
        assert!(declaration.uses(&at("board", "york"), NOTES, Use::Watch));
        assert!(!declaration.uses(&at("board", "york"), NOTES, Use::Produce));
        assert!(!declaration.uses(&at("board", "york"), "app:other@1", Use::Read));
        assert_eq!(declaration.consumers(NOTES), ["notes"]);
        assert_eq!(declaration.watchers(NOTES), ["board"]);
    }

    #[test]
    fn an_import_of_a_webassembly_component_no_one_component_exports_is_a_problem() {
        let mut declaration = declaration();
        let imports = &mut declaration
            .components
            .get_mut("board")
            .expect("board")
            .world
            .imports;
        imports.extend([
            MACHINE.into(),
            DNS.into(),
            "wasi:sockets/types@0.3.2".into(),
        ]);
        let unrouted = |interface: &str| Problem::Unrouted {
            component: "board".into(),
            interface: interface.into(),
        };
        assert_eq!(declaration.problems(), [unrouted(DNS), unrouted(MACHINE)]);
    }

    #[test]
    fn an_import_of_a_native_component_is_no_problem_without_an_exporter() {
        let mut declaration = declaration();
        let locket = declaration.components.get_mut("locket").expect("locket");
        locket.world.imports.push(MACHINE.into());
        declaration.components.remove("notes");
        declaration.topics.clear();
        let board = declaration.components.get_mut("board").expect("board");
        board.grants.topics.clear();
        assert_eq!(declaration.route("log", MESSAGING_INCOMING_HANDLER), None);
        assert_eq!(declaration.problems(), Vec::new());
    }

    #[test]
    fn wasi_http_handler_is_no_problem_without_an_exporter() {
        let mut declaration = declaration();
        let board = declaration.components.get_mut("board").expect("board");
        board.world.imports.push(HTTP_HANDLER.into());
        assert_eq!(declaration.exporters(HTTP_HANDLER), Vec::<&str>::new());
        assert_eq!(declaration.problems(), Vec::new());
    }

    #[test]
    fn a_host_the_declaration_does_not_state_is_a_problem() {
        let mut declaration = declaration();
        declaration
            .components
            .get_mut("board")
            .expect("board")
            .hosts
            .push("bath".into());
        assert_eq!(
            declaration.problems(),
            [Problem::UnknownHost {
                component: "board".into(),
                host: "bath".into()
            }]
        );
    }

    #[test]
    fn a_store_host_the_declaration_does_not_state_is_a_problem() {
        let mut declaration = declaration();
        declaration.stores.push("bath".into());
        assert_eq!(
            declaration.problems(),
            [Problem::UnknownStore("bath".into())]
        );
    }

    #[test]
    fn a_name_two_components_serve_is_a_problem() {
        let mut declaration = declaration();
        for component in ["notes", "board"] {
            let component = declaration
                .components
                .get_mut(component)
                .expect("component");
            component.names.push("example.org".into());
        }
        assert_eq!(
            declaration.problems(),
            [Problem::NamedTwice("example.org".into())]
        );
    }

    #[test]
    fn a_grant_on_a_topic_the_declaration_does_not_state_is_a_problem() {
        let mut declaration = declaration();
        let board = declaration.components.get_mut("board").expect("board");
        board
            .grants
            .containers
            .insert("app:files@1".into(), Mode::Read);
        assert_eq!(
            declaration.problems(),
            [Problem::UnknownTopic {
                component: "board".into(),
                topic: "app:files@1".into()
            }]
        );
    }

    #[test]
    fn watching_or_consuming_without_exporting_the_handler_is_a_problem() {
        const OTHER: &str = "app:other@1";
        let mut declaration = declaration();
        declaration.topics.insert(OTHER.into(), Keep::Newest);
        let notes = declaration.components.get_mut("notes").expect("notes");
        grant(notes, NOTES, &[Use::Produce, Use::Consume, Use::Watch]);
        let board = declaration.components.get_mut("board").expect("board");
        grant(board, OTHER, &[Use::Consume]);
        let unhandled = |component: &str, topic: &str, how| Problem::Unhandled {
            component: component.into(),
            topic: topic.into(),
            how,
        };
        assert_eq!(
            declaration.problems(),
            [
                unhandled("board", OTHER, Use::Consume),
                unhandled("notes", NOTES, Use::Watch)
            ]
        );
    }

    #[test]
    fn a_topic_two_components_consume_is_a_problem() {
        let mut declaration = declaration();
        let board = declaration.components.get_mut("board").expect("board");
        board.world.exports.push(MESSAGING_INCOMING_HANDLER.into());
        grant(board, NOTES, &[Use::Read, Use::Watch, Use::Consume]);
        assert_eq!(
            declaration.problems(),
            [Problem::ConsumedTwice(NOTES.into())]
        );
    }

    #[test]
    fn a_person_is_listed_by_an_access_of_their_address_or_its_domain_and_opens_what_lists_them() {
        let mut declaration = declaration();
        let notes = declaration.components.get_mut("notes").expect("notes");
        notes.access = vec![Access::Address("alice@example.org".into())];
        let board = declaration.components.get_mut("board").expect("board");
        board.access = vec![Access::Public, Access::Domain("example.net".into())];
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
            Keep a0948be72b67b819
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
            Keep,
        ));
    }
}
