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
use crate::kernel::{Diagnostic, Status};
use crate::{Event, Interface, Name, TopicName};

/// The kernel, on every host.
pub const KERNEL: Name = Name::from_static("kernel");

/// The database, on every host: its primary on the host with the role `database`, a follower on
/// a host with the role `replica`, and a client of the primary on any other.
pub const DATABASE: Name = Name::from_static("database");

/// The way into a host, on every host: it runs the host's own login.
pub const LOGIN: Name = Name::from_static("login");

/// Returns each native component by name, as a declaration lists it, with its world and
/// connections: on `hosts`, and at the operator's site but for [`LOGIN`].
///
/// The kernel reads [`Envelope::TOPIC`] and [`Status::TOPIC`], publishes [`Status::TOPIC`] and
/// [`Diagnostic::TOPIC`], and sends requests to the `wasi:http/handler` of each of `apps`. Each
/// instance of the database calls the others through `locket:database/peer`. The login runs any
/// program of its host.
///
/// # Panics
///
/// Panics if a topic of locket's own is not a name, which no topic is.
#[must_use]
pub fn components(hosts: &[Name], apps: &[Name]) -> BTreeMap<Name, Component> {
    let component = |world: World, connections: Connections| Component {
        instance: Instance {
            source: Source::Native,
            world,
            settings: BTreeMap::new(),
            connections,
            memory: None,
        },
        hosts: hosts.to_vec(),
        operator: true,
        hostnames: Vec::new(),
        sealed: BTreeMap::new(),
    };
    let named = |topics: [TopicName; 2]| {
        topics.map(|topic| Names::only(topic.as_str()).expect("a topic is a name"))
    };
    let read = named([Envelope::TOPIC, Status::TOPIC]);
    let written = named([Status::TOPIC, Diagnostic::TOPIC]);
    let mut kernels = Connections::default()
        .with(database::READ, DATABASE, read)
        .with(database::WRITE, DATABASE, written);
    for app in apps {
        kernels = kernels.with(http::HANDLER, app.clone(), [Names::ALL]);
    }
    let peers = Connections::default().with(database::PEER, DATABASE, [Names::ALL]);
    let host = Connections::default().with(interface::kernel::PROGRAMS, KERNEL, [Names::ALL]);
    let login = Component {
        operator: false,
        ..component(login(), host)
    };
    BTreeMap::from([
        (KERNEL, component(kernel(), kernels)),
        (DATABASE, component(database(), peers)),
        (LOGIN, login),
    ])
}

include!(concat!(env!("OUT_DIR"), "/native.rs"));
