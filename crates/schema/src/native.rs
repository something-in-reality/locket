//! The native components: their names, their worlds, their connections, and the requests they send
//! each other across hosts.
//!
//! A native component is code linked into the kernel, declared like any other component with
//! [`Source::Native`]. The `locket` command adds each of the [`components`] to the declaration it
//! signs.

use std::collections::BTreeMap;

use crate::connection::{Connections, Names};
use crate::declaration::{Component, Envelope, Instance, Source, World};
use crate::interface::{self, database, http};
use crate::kernel::Status;
use crate::{Event, Interface, Name, TopicName};

/// The kernel, on every host.
pub const KERNEL: Name = Name::from_static("kernel");

/// The database, on its one host, which every other calls.
pub const DATABASE: Name = Name::from_static("database");

/// The one door to native code, on every host: it runs any program of its host as `root`, and the
/// host's own login as a user.
pub const UNSAFE: Name = Name::from_static("unsafe");

/// Returns each native component by name, as a declaration lists it, with its world and
/// connections: `kernel` on `hosts` and at the operator's site, `unsafe` on `hosts`, and `database`
/// on the host `database`.
///
/// The kernel hands its declarations to the kernels of the other hosts, reads and publishes
/// [`Envelope::TOPIC`] and [`Status::TOPIC`], and sends requests to the `wasi:http/handler` of each
/// of `apps`.
///
/// # Panics
///
/// Panics if a topic of locket's own is not a name, which no topic is.
#[must_use]
pub fn components(
    hosts: &[Name],
    database: Option<&Name>,
    apps: &[Name],
) -> BTreeMap<Name, Component> {
    let native = |world: World| Component {
        instance: Instance {
            source: Source::Native,
            world,
            settings: BTreeMap::new(),
            connections: Connections::default(),
            memory: None,
        },
        hosts: Vec::new(),
        operator: false,
        hostnames: Vec::new(),
        sealed: BTreeMap::new(),
    };
    let named = |topic: TopicName| Names::only(topic.as_str()).expect("a topic is a name");
    let topics = || [Envelope::TOPIC, Status::TOPIC].map(named);
    let mut kernels = native(kernel());
    let mut connections = Connections::default()
        .with(interface::kernel::HOST, KERNEL, [Names::ALL])
        .with(database::READ, DATABASE, topics())
        .with(database::WRITE, DATABASE, topics());
    for app in apps {
        connections = connections.with(http::HANDLER, app.clone(), [Names::ALL]);
    }
    kernels.instance.connections = connections;
    kernels.hosts = hosts.to_vec();
    kernels.operator = true;
    let mut unsafes = native(unsafe_());
    unsafes.hosts = hosts.to_vec();
    let mut databases = native(self::database());
    databases.hosts = database.cloned().into_iter().collect();
    BTreeMap::from([(KERNEL, kernels), (DATABASE, databases), (UNSAFE, unsafes)])
}

include!(concat!(env!("OUT_DIR"), "/native.rs"));
