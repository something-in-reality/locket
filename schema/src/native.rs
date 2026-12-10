//! The native components: their names, their worlds, their grants, and the requests they send
//! each other across hosts.
//!
//! A native component is code linked into the kernel, stated in the declaration like any other
//! with [`Source::Native`](crate::declaration::Source::Native). The `locket` command adds each of
//! [`components`] to the declaration it signs.

use std::collections::BTreeSet;

use postcard_schema::Schema;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::declaration::{Grants, Mode, Signed, Use, World};
use crate::interface::{
    BLOBSTORE, BLOBSTORE_CONTAINER, BLOBSTORE_TYPES, IDENTITY, KEYVALUE_ATOMICS, KEYVALUE_BATCH,
    KEYVALUE_STORE, KEYVALUE_WATCHER,
};
use crate::kernel::{Declare, Diagnostic, Status};
use crate::ssh::Open;
use crate::{Event, Name, TopicName};

/// The kernel, on every host.
pub const KERNEL: &str = "kernel";

/// The ordered record of events, on every host: a client everywhere, and the store on the store
/// hosts.
pub const LOG: &str = "log";

/// The objects, on every host: a host of the role `object` keeps what the log names, and any
/// other reads and writes through one.
pub const OBJECT: &str = "object";

/// The programs of the host, on every host.
pub const PROC: &str = "proc";

/// The remote shell, on every host.
pub const SSH: &str = "ssh";

/// A request a native component sends another, and the type of its response: the call of one
/// function of an interface.
///
/// Its value crosses as postcard; a stream it carries each way is the wire's.
pub trait Request: Serialize + DeserializeOwned + Schema + Send + 'static {
    /// The interface whose handler takes the request, as a world names it:
    /// `locket:kernel/kernel@1.0.0`.
    const INTERFACE: &'static str;
    /// The function of the interface it calls.
    const FUNCTION: &'static str;
    /// What the handler answers.
    type Response: Serialize + DeserializeOwned + Schema + Send + 'static;
}

/// Returns each native component's name, its world, and what its imports reach.
///
/// The kernel reads `locket:declaration` and publishes `locket:status` and `locket:diagnostic`.
/// `object` reads each of `containers`.
pub fn components<'a>(
    containers: impl IntoIterator<Item = &'a TopicName>,
) -> [(Name, World, Grants); 5] {
    use Use::{Produce, Read};
    let read = containers
        .into_iter()
        .map(|container| (container.clone(), Mode::Read))
        .collect();
    [
        (
            Name::from_static(KERNEL),
            kernel(),
            topics(&[
                (Signed::TOPIC, &[Read]),
                (Status::TOPIC, &[Produce]),
                (Diagnostic::TOPIC, &[Produce]),
            ]),
        ),
        (Name::from_static(LOG), log(), Grants::default()),
        (
            Name::from_static(OBJECT),
            object(),
            Grants {
                containers: read,
                ..Grants::default()
            },
        ),
        (Name::from_static(PROC), proc(), Grants::default()),
        (Name::from_static(SSH), ssh(), Grants::default()),
    ]
}

/// Returns the grants of the topics `uses` names, each used so.
fn topics(uses: &[(TopicName, &[Use])]) -> Grants {
    let topics = uses
        .iter()
        .map(|(topic, uses)| {
            (
                topic.clone(),
                uses.iter().copied().collect::<BTreeSet<Use>>(),
            )
        })
        .collect();
    Grants {
        topics,
        ..Grants::default()
    }
}

/// Returns the kernel's world: it reads `locket:declaration`, publishes `locket:status` and
/// `locket:diagnostic`, handles and sends [`Declare`], and serves each component its identity.
pub fn kernel() -> World {
    world(
        &[KEYVALUE_STORE, Declare::INTERFACE],
        &[Declare::INTERFACE, IDENTITY],
    )
}

/// Returns `log`'s world: it serves the topics as buckets, and tells each watcher its events.
pub fn log() -> World {
    world(
        &[KEYVALUE_WATCHER],
        &[KEYVALUE_STORE, KEYVALUE_ATOMICS, KEYVALUE_BATCH],
    )
}

/// Returns `object`'s world: it serves containers, whose objects are events of their topics, and
/// reads and writes content through `object` of a host of the role `object`.
pub fn object() -> World {
    world(
        &[KEYVALUE_STORE, crate::object::INTERFACE],
        &[
            BLOBSTORE_TYPES,
            BLOBSTORE_CONTAINER,
            BLOBSTORE,
            crate::object::INTERFACE,
        ],
    )
}

/// Returns `proc`'s world: it runs the programs of the host.
pub fn proc() -> World {
    world(&[], &[crate::interface::PROC])
}

/// Returns `ssh`'s world: it handles [`Open`].
pub fn ssh() -> World {
    world(&[], &[Open::INTERFACE])
}

/// Returns the world that imports `imports` and exports `exports`.
fn world(imports: &[&str], exports: &[&str]) -> World {
    let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
    World {
        imports: names(imports),
        exports: names(exports),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use identity::{Root, Seed};

    use super::*;
    use crate::declaration::{Component, Declaration, Host, Platform, Source};
    use crate::interface::{BUCKET, DNS, MACHINE};
    use crate::{Placement, Principal};

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn component(source: Source, world: World, grants: Grants, hosts: &[&str]) -> Component {
        Component {
            source,
            world,
            hosts: hosts.iter().map(|&host| name(host)).collect(),
            hostnames: Vec::new(),
            settings: BTreeMap::new(),
            grants,
            memory: 0,
        }
    }

    /// A container of the tests.
    const FILES: TopicName = TopicName::from_static("app:files@1");

    #[test]
    fn native_components_on_every_host_are_served_and_reach_each_other() {
        let every = ["exeter", "york"];
        let mut components: BTreeMap<Name, Component> = components([&FILES])
            .into_iter()
            .map(|(native, world, grants)| {
                (native, component(Source::Native, world, grants, &every))
            })
            .collect();
        let wasm = Source::Release;
        let wasm_components: [(&str, &[&str], &[&str]); 3] = [
            ("nix", &[crate::interface::PROC], &[crate::nix::STORE]),
            ("cloudflare", &[], &[DNS, BUCKET]),
            ("google-cloud", &[], &[MACHINE, BUCKET]),
        ];
        for (wasm_component, imports, exports) in wasm_components {
            let world = world(imports, exports);
            let grants = Grants::default();
            components.insert(
                name(wasm_component),
                component(wasm.clone(), world, grants, &every[..1]),
            );
        }
        let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("a seed");
        let host = |host_name: &str| Host {
            id: root.child(&name("home")).child(&name(host_name)).id(),
            platform: Platform::Aarch64Linux,
            system: None,
            machine: None,
            objects: None,
            hostnames: BTreeMap::new(),
        };
        let declaration = Declaration {
            locket: name("home"),
            serial: 1,
            hosts: every
                .map(|host_name| (name(host_name), host(host_name)))
                .into(),
            logs: vec![name("exeter")],
            objects: vec![name("exeter")],
            builders: Vec::new(),
            edges: Vec::new(),
            components,
            topics: crate::retention()
                .into_iter()
                .chain([(FILES, crate::Retention::Compact)])
                .collect(),
        };
        assert_eq!(declaration.problems(), Vec::new());
        assert_eq!(declaration.logs(), ["exeter"]);
        let placed = |component: &str, host: &str| Placement {
            component: name(component),
            host: name(host),
        };
        assert!(declaration.uses(&placed(KERNEL, "york"), &Status::TOPIC, Use::Produce));
        assert!(declaration.uses(&placed(KERNEL, "york"), &Signed::TOPIC, Use::Read));
        assert!(!declaration.uses(&placed(KERNEL, "york"), &Signed::TOPIC, Use::Produce));
        assert!(declaration.uses(&placed(OBJECT, "york"), &FILES, Use::Read));
        assert!(!declaration.uses(&placed(OBJECT, "york"), &FILES, Use::Produce));
        let operator = Principal::Operator;
        assert!(declaration.grants(&operator, &Signed::TOPIC, Use::Produce));
        assert!(!declaration.grants(&Principal::Anonymous, &Signed::TOPIC, Use::Read));
    }
}
