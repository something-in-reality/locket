//! The native components: code linked into the kernel, which the `locket` command adds to each
//! declaration.

use std::collections::BTreeMap;

use crate::declaration::{Component, Envelope, World, retention};
use crate::kernel::Status;
use crate::{Event as _, Interface, Name, TopicName};

pub const KERNEL: Name = Name::from_static("kernel");

pub const DATABASE: Name = Name::from_static("database");

/// Runs any program of its host as `root`, and the host's own login as a user.
pub const UNSAFE: Name = Name::from_static("unsafe");

/// Returns whether `component` is a native one, which every kernel has.
#[must_use]
pub fn is(component: &Name) -> bool {
    [KERNEL, DATABASE, UNSAFE].contains(component)
}

/// Returns each native component as a declaration lists it.
#[must_use]
pub fn components(hosts: &[Name], database: &Name) -> BTreeMap<Name, Component> {
    let retention = BTreeMap::from(retention());
    let native = |world: World, hosts: &[Name], topics: &[TopicName]| Component {
        world,
        hosts: hosts.to_vec(),
        hostnames: Vec::new(),
        sealed: BTreeMap::new(),
        topics: (topics.iter())
            .map(|topic| (topic.clone(), retention[topic]))
            .collect(),
    };
    let on = std::slice::from_ref(database);
    BTreeMap::from([
        (
            KERNEL,
            native(kernel(), hosts, &[Envelope::TOPIC, Status::TOPIC]),
        ),
        (DATABASE, native(self::database(), on, &[])),
        (UNSAFE, native(unsafe_(), hosts, &[])),
    ])
}

include!(concat!(env!("OUT_DIR"), "/native.rs"));
