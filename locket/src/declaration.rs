//! `locket:declaration@1`: the whole system as stated.
//!
//! A [`Declaration`] is `locket.toml` and the worlds, evaluated: every host, every component,
//! and what each may reach. `deploy` publishes it; every kernel applies the newest.
//!
//! The routes are a pure function of it. A component's world lists its lines; [`route`] binds an
//! import to the component whose export serves it, and [`admits`] says whether a principal may
//! send to a component. Every kernel and `log` decide by these two functions and nothing else.
//!
//! [`route`]: Declaration::route
//! [`admits`]: Declaration::admits

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Blob, Event, Interface, Placement, Principal, Request as _, blob, log, nix};

/// The whole system as stated: hosts, components, and through their worlds the routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declaration {
    /// The locket's name.
    pub locket: String,
    /// Each host, by name.
    pub hosts: BTreeMap<String, Host>,
    /// Each component, by name.
    pub components: BTreeMap<String, Component>,
    /// The public keys whose tokens name a person: the key of `authentication` on each host it
    /// runs on.
    pub issuers: Vec<[u8; 32]>,
}

impl Event for Declaration {
    const TOPIC: &'static str = "locket:declaration@1";
    type Key = ();

    fn key(&self) {}

    fn blobs(&self) -> Vec<Blob> {
        let systems = self.hosts.values().filter_map(|host| host.system.as_ref());
        let components = self.components.values().map(|component| match &component.source {
            Source::Blob(blob) => blob,
            Source::Derivation(derivation) => &derivation.closure,
        });
        systems.map(|system| &system.closure).chain(components).cloned().collect()
    }
}

/// A machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Host {
    /// The public half of its kernel's key, which its seed derives: who it is on the wire.
    pub id: [u8; 32],
    /// What it runs on.
    pub platform: Platform,
    /// The system its modules evaluate to, which `nix` realises and `nixos` or `nix-darwin`
    /// switches it to. `None` for a host locket does not switch.
    pub system: Option<nix::Derivation>,
    /// What makes the machine. `None` for a machine that exists.
    pub machine: Option<Machine>,
}

/// The platform of a host, in nix's names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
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

/// What makes a host's machine: a component that handles [`machine`](crate::machine), and the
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
    /// Where its WebAssembly comes from.
    pub source: Source,
    /// The lines of its world outside WASI.
    pub world: Vec<Line>,
    /// Where it runs.
    pub hosts: Hosts,
    /// The DNS names it serves through `reverse-proxy`.
    pub names: Vec<String>,
    /// Who may open those names.
    pub access: Vec<Access>,
    /// Its settings, which it reads through `wasi:config`.
    pub settings: BTreeMap<String, Setting>,
    /// What its WASI imports and `proc` reach.
    pub grants: Grants,
    /// The most memory an instance of it holds, in bytes.
    pub memory: u64,
}

/// Where a component's WebAssembly comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Source {
    /// A blob: one of locket's own components, which ship built.
    Blob(Blob),
    /// A derivation, which `nix` realises; [`nix::Run::Built`] names the blob.
    Derivation(nix::Derivation),
}

/// Where a component runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Hosts {
    /// On each of these hosts, as one replica each.
    Named(Vec<String>),
    /// In the `locket` process of an operator, while it runs.
    Operator,
}

pub use world::Line;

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

/// A setting of a component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Setting {
    /// A value.
    Value(String),
    /// A secret, sealed to each host the component runs on, by the host's name: the encoding of
    /// `identity::Sealed`, under the host's seed, with the component's name and the setting's as
    /// its two parts of associated data. A component of an operator's holds one, by `operator`,
    /// sealed as to a host of that name.
    Sealed(BTreeMap<String, Vec<u8>>),
}

/// What a component's WASI imports and `proc` reach. An import with no grant reaches nothing.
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
}

/// How a component reaches a path of its host.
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
    /// The TCP ports it listens on.
    pub listen: Vec<u16>,
    /// The addresses it connects to, each `host:port`.
    pub connect: Vec<String>,
}

/// The topics a host's kernel reads.
const HOST_TOPICS: [&str; 2] = [Declaration::TOPIC, nix::Run::TOPIC];

impl Declaration {
    /// Returns the components that export `package`'s `handler`.
    pub fn handlers(&self, package: &str) -> Vec<&str> {
        let line = |line: &Line| line.interface == Interface::Handler && line.package == package;
        self.components
            .iter()
            .filter(|(_, component)| component.world.iter().any(line))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Returns the one component that exports `package`'s `handler`, or `None` where none or
    /// several do.
    pub fn handler(&self, package: &str) -> Option<&str> {
        match self.handlers(package)[..] {
            [handler] => Some(handler),
            _ => None,
        }
    }

    /// Returns the component the import `interface` of `package` in `component`'s world is
    /// routed to: for `client`, the package's one handler; for a topic's three, `log`.
    ///
    /// Returns `None` where the world has no such line, or no one component serves it.
    pub fn route(&self, component: &str, package: &str, interface: Interface) -> Option<&str> {
        let world = &self.components.get(component)?.world;
        if !world.iter().any(|line| line.interface == interface && line.package == package) {
            return None;
        }
        match interface {
            Interface::Handler => None,
            Interface::Client => self.handler(package),
            Interface::Producer | Interface::Reader | Interface::Consumer => {
                self.handler(log::Request::PACKAGE)
            }
        }
    }

    /// Returns the host that serves a request for `component` sent from `from`: `from` itself
    /// where the component runs there, or else the first of its hosts.
    ///
    /// Returns `None` for a component no host runs.
    pub fn host<'a>(&'a self, component: &str, from: &'a str) -> Option<&'a str> {
        match &self.components.get(component)?.hosts {
            Hosts::Named(hosts) if hosts.iter().any(|host| host == from) => Some(from),
            Hosts::Named(hosts) => hosts.first().map(String::as_str),
            Hosts::Operator => None,
        }
    }

    /// Returns whether the declaration places `placement`'s component on its host.
    pub fn places(&self, placement: &Placement) -> bool {
        match self.components.get(&placement.component).map(|component| &component.hosts) {
            Some(Hosts::Named(hosts)) => hosts.contains(&placement.host),
            Some(Hosts::Operator) | None => false,
        }
    }

    /// Returns whether `principal` may send on the interface `interface` of `package` to the
    /// component `target`.
    ///
    /// | Principal | May |
    /// |---|---|
    /// | Operator | Anything |
    /// | Component | What [`route`](Declaration::route) binds to `target` |
    /// | Host | Read blobs, and the topics of the declaration and of builds |
    /// | Person, anonymous | Nothing: they reach a component only through its names |
    pub fn admits(
        &self,
        principal: &Principal,
        target: &str,
        package: &str,
        interface: Interface,
    ) -> bool {
        match principal {
            Principal::Operator => true,
            Principal::Component(placement) => {
                self.places(placement)
                    && self.route(&placement.component, package, interface) == Some(target)
            }
            Principal::Host(host) => {
                let blob = interface == Interface::Client && package == blob::Request::PACKAGE;
                let topic = interface == Interface::Reader && HOST_TOPICS.contains(&package);
                let served = if blob { package } else { log::Request::PACKAGE };
                self.hosts.contains_key(host)
                    && (blob || topic)
                    && self.handler(served) == Some(target)
            }
            Principal::Person(_) | Principal::Anonymous => false,
        }
    }

    /// Returns whether `principal` may use the interface `interface` of `topic`: what `log`
    /// authorizes each request by.
    pub fn authorizes(&self, principal: &Principal, topic: &str, interface: Interface) -> bool {
        match principal {
            Principal::Operator => true,
            Principal::Component(placement) => {
                self.places(placement)
                    && self.route(&placement.component, topic, interface).is_some()
            }
            Principal::Host(host) => {
                self.hosts.contains_key(host)
                    && interface == Interface::Reader
                    && HOST_TOPICS.contains(&topic)
            }
            Principal::Person(_) | Principal::Anonymous => false,
        }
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
        let lists = |access: &Access| match (access, principal) {
            (Access::Public, _) => true,
            (Access::Address(address), Principal::Person(person)) => address == person,
            (Access::Domain(domain), Principal::Person(person)) => {
                person.rsplit_once('@').is_some_and(|(_, of)| of == domain)
            }
            _ => false,
        };
        matches!(principal, Principal::Operator) || component.access.iter().any(lists)
    }

    /// Returns what keeps the declaration from being applied: an import no one component serves,
    /// a host a component names that the declaration does not state, a name two components
    /// serve.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for (name, component) in &self.components {
            for line in &component.world {
                if line.interface != Interface::Handler
                    && self.route(name, &line.package, line.interface).is_none()
                {
                    problems.push(format!(
                        "no one component serves `{}/{}`, which `{name}` imports",
                        line.package, line.interface
                    ));
                }
            }
            if let Hosts::Named(hosts) = &component.hosts {
                for host in hosts.iter().filter(|host| !self.hosts.contains_key(*host)) {
                    problems.push(format!("`{name}` runs on `{host}`, which is no host"));
                }
            }
            for served in &component.names {
                if self.named(served) != Some(name) {
                    problems.push(format!("two components serve `{served}`"));
                }
            }
        }
        problems.sort();
        problems.dedup();
        problems
    }
}
