//! The native components: their names, their worlds, their grants, and the requests they send
//! each other across hosts.
//!
//! A native component is code linked into the kernel, declared like any other component with
//! [`Source::Native`]. The `locket` command adds each of the [`components`] to the declaration it
//! signs.

use std::collections::BTreeMap;

use crate::declaration::{Component, Envelope, Grants, Instance, Mode, Source, World};
use crate::kernel::{Diagnostic, Status};
use crate::{Event, Interface, Name};

/// The kernel, on every host.
pub const KERNEL: Name = Name::from_static("kernel");

/// The database, on every host: its primary on the host with the role `database`, a follower on
/// a host with the role `replica`, and a client of the primary on any other.
pub const DATABASE: Name = Name::from_static("database");

/// Returns each native component by name, as a declaration lists it: on `hosts` and at the
/// operator's site, with its world and grants.
///
/// The kernel reads [`Envelope::TOPIC`] and publishes [`Status::TOPIC`] and
/// [`Diagnostic::TOPIC`].
#[must_use]
pub fn components(hosts: &[Name]) -> BTreeMap<Name, Component> {
    let component = |world: World, grants: Grants| Component {
        instance: Instance {
            source: Source::Native,
            world,
            settings: BTreeMap::new(),
            grants,
            memory: None,
        },
        hosts: hosts.to_vec(),
        operator: true,
        hostnames: Vec::new(),
        sealed: BTreeMap::new(),
    };
    let topics = BTreeMap::from([
        (Envelope::TOPIC, Mode::Read),
        (Status::TOPIC, Mode::Write),
        (Diagnostic::TOPIC, Mode::Write),
    ]);
    let grants = Grants {
        topics,
        ..Grants::default()
    };
    BTreeMap::from([
        (KERNEL, component(kernel(), grants)),
        (DATABASE, component(database(), Grants::default())),
    ])
}

include!(concat!(env!("OUT_DIR"), "/native.rs"));
