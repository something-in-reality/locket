//! `locket:declaration@1`: the whole system as stated, signed by the locket's key.
//!
//! A [`Declaration`] is `locket.toml` and the worlds, evaluated and built: every host, every
//! component, and what each may reach. `deploy` publishes it as [`Signed`]; every kernel applies
//! the newest whose signature the locket's key made and whose serial is above the one it holds.
//! Signing and verifying are `identity`'s.
//!
//! The routes are a pure function of it. A component's world lists its lines; [`route`] binds an
//! import to the component whose export serves it, and [`admits`] says whether a principal may
//! send to a component. Every kernel decides by these and nothing else.
//!
//! [`route`]: Declaration::route
//! [`admits`]: Declaration::admits

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
pub use world::{Line, Wasi, World};

use crate::{Blob, Event, Import, Interface, Placement, Principal, Request as _, decode, log, nix};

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

    /// Returns the blobs of the components the declaration names; none where it does not
    /// decode.
    fn blobs(&self) -> Vec<Blob> {
        decode::<Declaration>(&self.declaration)
            .map(|declaration| declaration.blobs())
            .unwrap_or_default()
    }
}

/// The whole system as stated: hosts, components, and through their worlds the routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declaration {
    /// The locket's name.
    pub locket: String,
    /// One more than the declaration it replaces.
    pub serial: u64,
    /// Each host, by name.
    pub hosts: BTreeMap<String, Host>,
    /// Each component, by name.
    pub components: BTreeMap<String, Component>,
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
    /// switches it to. `None` for a host locket does not switch.
    pub system: Option<nix::StorePath>,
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
    /// What it runs as.
    pub source: Source,
    /// Every line of its world: its packages', WASI's, and the native interfaces'.
    pub world: World,
    /// The hosts it runs on, one replica each.
    pub hosts: Vec<String>,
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

/// What a component runs as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Source {
    /// WebAssembly, as a blob.
    Blob(Blob),
    /// Native code linked into the kernel, named in [`native`](crate::native).
    Native,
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

impl Declaration {
    /// Returns the blobs of its components' WebAssembly.
    pub fn blobs(&self) -> Vec<Blob> {
        let blob = |component: &Component| match &component.source {
            Source::Blob(blob) => Some(blob.clone()),
            Source::Native => None,
        };
        self.components.values().filter_map(blob).collect()
    }

    /// Returns the components that export `package`'s `handler`.
    pub fn handlers(&self, package: &str) -> Vec<&str> {
        self.components
            .iter()
            .filter(|(_, component)| component.world.states(package, Interface::Handler))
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

    /// Returns the components that serve `import` of `component`'s world: for a `client`, the
    /// package's handlers; for a topic's three, `log`'s.
    ///
    /// Returns none where the world has no such import.
    pub fn routes(&self, component: &str, import: &Import) -> Vec<&str> {
        let states = |component: &Component| component.world.states(&import.package, import.interface);
        if !self.components.get(component).is_some_and(states) {
            return Vec::new();
        }
        match import.interface {
            Interface::Handler => Vec::new(),
            Interface::Client => self.handlers(&import.package),
            Interface::Producer | Interface::Reader | Interface::Consumer => {
                self.handlers(log::Named::PACKAGE)
            }
        }
    }

    /// Returns the one component `import` in `component`'s world is routed to.
    ///
    /// Returns `None` where the world has no such import, or no one component serves it.
    pub fn route(&self, component: &str, import: &Import) -> Option<&str> {
        match self.routes(component, import)[..] {
            [route] => Some(route),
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

    /// Returns whether `principal` may send a request on `import` to the component `target`.
    ///
    /// A component may, where the declaration places it and `target` is among the
    /// [`routes`](Declaration::routes) of that import. Nobody else may: a person reaches a
    /// component only through its names.
    pub fn admits(&self, principal: &Principal, target: &str, import: &Import) -> bool {
        let Principal::Component(placement) = principal else {
            return false;
        };
        self.places(placement) && self.routes(&placement.component, import).contains(&target)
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
        component.access.iter().any(lists)
    }

    /// Returns the hosts of the components whose world imports `wasi:http/handler`: the hosts
    /// the locket's names point at.
    pub fn edge(&self) -> Vec<&str> {
        let mut hosts: Vec<&str> = self
            .components
            .values()
            .filter(|component| component.world.wasi.contains(&Wasi::HttpHandlerImport))
            .flat_map(|component| component.hosts.iter().map(String::as_str))
            .collect();
        hosts.sort_unstable();
        hosts.dedup();
        hosts
    }

    /// Returns the store hosts: the hosts of `log`'s handler, the first leading.
    pub fn stores(&self) -> Vec<&str> {
        self.handler(log::Named::PACKAGE)
            .and_then(|log| self.components.get(log))
            .map(|log| log.hosts.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// Returns what keeps the declaration from being applied: an import no component serves, a
    /// host a component names that the declaration does not state, a name two components serve.
    ///
    /// An import of a package's `client` that several components handle is served where the
    /// importing component is native, which sends to each by name.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for (name, component) in &self.components {
            for line in &component.world.lines {
                if line.interface == Interface::Handler {
                    continue;
                }
                let import = Import { package: line.package.clone(), interface: line.interface };
                let by_name = line.interface == Interface::Client
                    && component.source == Source::Native
                    && self.handlers(&line.package).len() > 1;
                if self.route(name, &import).is_none() && !by_name {
                    problems.push(format!(
                        "no one component serves `{}/{}`, which `{name}` imports",
                        line.package, line.interface
                    ));
                }
            }
            for host in component.hosts.iter().filter(|host| !self.hosts.contains_key(*host)) {
                problems.push(format!("`{name}` runs on `{host}`, which is no host"));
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

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;
    use crate::Hash;

    fn component(source: Source, hosts: &[&str], lines: &[(&str, Interface)]) -> Component {
        let lines = lines
            .iter()
            .map(|&(package, interface)| Line { package: package.into(), interface })
            .collect();
        Component {
            source,
            world: World { lines, ..World::default() },
            hosts: hosts.iter().map(|&host| host.into()).collect(),
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    fn wasm() -> Source {
        Source::Blob(Blob { hash: Hash([0; 32]), size: 0, media_type: "application/wasm".into() })
    }

    fn host() -> Host {
        Host { id: [0; 32], platform: Platform::Aarch64Linux, system: None, machine: None }
    }

    fn declaration() -> Declaration {
        let components = [
            ("log", component(wasm(), &["exeter", "york"], &[("locket:log@1", Interface::Handler)])),
            (
                "nix",
                component(
                    wasm(),
                    &["exeter"],
                    &[("locket:run@1", Interface::Producer), ("locket:mail@1", Interface::Client)],
                ),
            ),
            ("resend", component(wasm(), &["york"], &[("locket:mail@1", Interface::Handler)])),
            ("cloudflare", component(wasm(), &["exeter"], &[("locket:dns@1", Interface::Handler)])),
            ("porkbun", component(wasm(), &["exeter"], &[("locket:dns@1", Interface::Handler)])),
            ("locket", component(Source::Native, &["exeter"], &[("locket:dns@1", Interface::Client)])),
        ];
        Declaration {
            locket: "home".into(),
            serial: 1,
            hosts: [("exeter".into(), host()), ("york".into(), host())].into(),
            components: components.into_iter().map(|(name, c)| (name.into(), c)).collect(),
            issuer: None,
        }
    }

    fn at(component: &str, host: &str) -> Principal {
        Principal::Component(Placement { component: component.into(), host: host.into() })
    }

    fn import(package: &str, interface: Interface) -> Import {
        Import { package: package.into(), interface }
    }

    #[test]
    fn a_component_is_admitted_where_its_import_is_routed() {
        let declaration = declaration();
        let run = import("locket:run@1", Interface::Producer);
        let mail = import("locket:mail@1", Interface::Client);
        assert_eq!(declaration.route("nix", &run), Some("log"));
        assert!(declaration.admits(&at("nix", "exeter"), "log", &run));
        assert!(declaration.admits(&at("nix", "exeter"), "resend", &mail));
        assert!(!declaration.admits(&at("nix", "york"), "log", &run));
        assert!(!declaration.admits(&at("nix", "exeter"), "resend", &run));
        assert!(!declaration.admits(&Principal::Anonymous, "log", &run));
        let dns = import("locket:dns@1", Interface::Client);
        assert_eq!(declaration.route("locket", &dns), None);
        assert!(declaration.admits(&at("locket", "exeter"), "porkbun", &dns));
        assert!(!declaration.admits(&at("nix", "exeter"), "porkbun", &dns));
        assert_eq!(declaration.stores(), ["exeter", "york"]);
        assert_eq!(declaration.problems(), Vec::<String>::new());
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Signed f080ca28107b4521
            Declaration ab8a3a02b708e4aa
            Issuer 6e2903299fa60fd6
            Host a075cb08dcc2dd09
            Platform 91d79741f9eda383
            Machine 0ecc51d4445973ab
            Component 171209dc763e7616
            Source 73c0ac20976f0c0e
            Access bc5598ec4b149443
            Setting 7abaeaeaa71feb77
            Grants c58c8423e8567c3e
            Mode 1d104b3630824737
            Sockets d705485cb5b87d66
        "#]].assert_eq(&schemas!(
            Signed, Declaration, Issuer, Host, Platform, Machine, Component, Source, Access,
            Setting, Grants, Mode, Sockets,
        ));
    }
}
