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
    BLOBSTORE, BLOBSTORE_CONTAINER, BLOBSTORE_TYPES, BUCKET, COMPONENT_TYPES, DEPLOY, DNS,
    KEYVALUE_ATOMICS, KEYVALUE_BATCH, KEYVALUE_STORE, KEYVALUE_WATCHER, MACHINE,
    MESSAGING_INCOMING_HANDLER, MESSAGING_PRODUCER, MESSAGING_TYPES,
};
use crate::kernel::{Declare, Diagnostic, Status};
use crate::log::{DeadLetter, Position};
use crate::nix::{Run, Switch};
use crate::ssh::Session;
use crate::{Event, Name, Topic};

/// The kernel, on every host.
pub const KERNEL: &str = "kernel";

/// The ordered record of events, on every host: a client everywhere, and the store on the store
/// hosts.
pub const LOG: &str = "log";

/// The blobs, on every host: every host holds a store, and a store host keeps what the log names.
pub const BLOB: &str = "blob";

/// The programs of the host, on every host.
pub const PROC: &str = "proc";

/// The remote shell, on every host.
pub const SSH: &str = "ssh";

/// The command's own requests, on the host it runs on.
pub const LOCKET: &str = "locket";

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
/// `log` keeps `locket:position` and publishes `locket:dead-letter`. `blob` reads each of
/// `containers`. The command publishes `locket:declaration` and reads the topics it renders.
pub fn components<'a>(
    containers: impl IntoIterator<Item = &'a Topic>,
) -> [(Name, World, Grants); 6] {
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
        (
            Name::from_static(LOG),
            log(),
            topics(&[
                (Position::TOPIC, &[Read, Produce]),
                (DeadLetter::TOPIC, &[Produce]),
            ]),
        ),
        (
            Name::from_static(BLOB),
            blob(),
            Grants {
                containers: read,
                ..Grants::default()
            },
        ),
        (Name::from_static(PROC), proc(), Grants::default()),
        (Name::from_static(SSH), ssh(), Grants::default()),
        (
            Name::from_static(LOCKET),
            locket(),
            topics(&[
                (Signed::TOPIC, &[Read, Produce]),
                (Status::TOPIC, &[Read]),
                (Diagnostic::TOPIC, &[Read]),
                (Run::TOPIC, &[Read]),
                (Switch::TOPIC, &[Read]),
            ]),
        ),
    ]
}

/// Returns the grants of the topics `uses` names, each used so.
fn topics(uses: &[(Topic, &[Use])]) -> Grants {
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
/// `locket:diagnostic`, handles and sends [`Declare`], and serves the types every interface
/// between components shares.
pub fn kernel() -> World {
    world(
        &[KEYVALUE_STORE, MESSAGING_PRODUCER, Declare::INTERFACE],
        &[COMPONENT_TYPES, Declare::INTERFACE],
    )
}

/// Returns `log`'s world: it serves the topics as buckets and as messages, tells each watcher
/// and consumer their events, and handles and sends its own requests between hosts
/// ([`log::Request`](crate::log::Request)).
pub fn log() -> World {
    let between = crate::log::Request::INTERFACE;
    world(
        &[KEYVALUE_WATCHER, MESSAGING_INCOMING_HANDLER, between],
        &[
            KEYVALUE_STORE,
            KEYVALUE_ATOMICS,
            KEYVALUE_BATCH,
            MESSAGING_TYPES,
            MESSAGING_PRODUCER,
            between,
        ],
    )
}

/// Returns `blob`'s world: it serves containers, whose objects are events of their topics.
pub fn blob() -> World {
    world(
        &[KEYVALUE_STORE],
        &[BLOBSTORE_TYPES, BLOBSTORE_CONTAINER, BLOBSTORE],
    )
}

/// Returns `proc`'s world: it runs the programs of the host.
pub fn proc() -> World {
    world(&[], &[crate::interface::PROC])
}

/// Returns `ssh`'s world: it handles [`Session`].
pub fn ssh() -> World {
    world(&[], &[Session::INTERFACE])
}

/// Returns the command's world: it sends to `deploy`, the providers, `ssh` and the kernels,
/// publishes the declaration, and reads the topics it renders.
pub fn locket() -> World {
    world(
        &[
            DEPLOY,
            MACHINE,
            DNS,
            BUCKET,
            Session::INTERFACE,
            Declare::INTERFACE,
            KEYVALUE_STORE,
            MESSAGING_PRODUCER,
        ],
        &[],
    )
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
    use crate::Hash;
    use crate::blob::Object;
    use crate::declaration::{Component, Declaration, Host, Platform, Source};
    use crate::{Placement, Principal};

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn component(source: Source, world: World, grants: Grants, hosts: &[&str]) -> Component {
        Component {
            source,
            world,
            hosts: hosts.iter().map(|&host| name(host)).collect(),
            names: Vec::new(),
            settings: BTreeMap::new(),
            grants,
            memory: 0,
        }
    }

    #[test]
    fn native_components_on_every_host_are_served_and_reach_each_other() {
        let every = ["exeter", "york"];
        let mut components: BTreeMap<Name, Component> = components([&crate::blob::COMPONENT])
            .into_iter()
            .map(|(native, world, grants)| {
                let hosts = if native == LOCKET {
                    &every[..1]
                } else {
                    &every[..]
                };
                (native, component(Source::Native, world, grants, hosts))
            })
            .collect();
        let wasm = Source::Blob(Object {
            hash: Hash([0; 32]),
            size: 0,
        });
        let wasm_components: [(&str, &[&str], &[&str]); 3] = [
            (
                "deploy",
                &[COMPONENT_TYPES, crate::interface::PROC],
                &[DEPLOY],
            ),
            ("cloudflare", &[COMPONENT_TYPES], &[DNS, BUCKET]),
            ("google-cloud", &[COMPONENT_TYPES], &[MACHINE, BUCKET]),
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
        };
        let declaration = Declaration {
            locket: name("home"),
            serial: 1,
            hosts: every
                .map(|host_name| (name(host_name), host(host_name)))
                .into(),
            stores: vec![name("exeter")],
            components,
            topics: crate::keep().into_iter().collect(),
        };
        assert_eq!(declaration.problems(), Vec::new());
        assert_eq!(declaration.stores(), ["exeter"]);
        let placed = |component: &str, host: &str| Placement {
            component: name(component),
            host: name(host),
        };
        let log = |host: &str| Principal::Component(placed(LOG, host));
        let between = crate::log::Request::INTERFACE;
        assert!(declaration.admits(&log("york"), LOG, between));
        assert!(declaration.admits(&log("exeter"), LOG, between));
        assert!(declaration.uses(&placed(KERNEL, "york"), &Status::TOPIC, Use::Produce));
        assert!(declaration.uses(&placed(KERNEL, "york"), &Signed::TOPIC, Use::Read));
        assert!(!declaration.uses(&placed(KERNEL, "york"), &Signed::TOPIC, Use::Produce));
        assert!(declaration.uses(&placed(LOG, "york"), &Position::TOPIC, Use::Produce));
        assert!(declaration.uses(&placed(BLOB, "york"), &crate::blob::COMPONENT, Use::Read));
        assert!(!declaration.uses(&placed(BLOB, "york"), &crate::blob::COMPONENT, Use::Produce));
        assert!(declaration.uses(&placed(LOCKET, "exeter"), &Signed::TOPIC, Use::Produce));
        assert!(!declaration.uses(&placed(LOCKET, "york"), &Signed::TOPIC, Use::Produce));
    }
}
