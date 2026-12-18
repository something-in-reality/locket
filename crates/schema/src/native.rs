//! The native components: their names, their worlds, their grants, and the requests they send
//! each other across hosts.
//!
//! A native component is code linked into the kernel, declared like any other component with
//! [`Source::Native`](crate::declaration::Source::Native). The `locket` command adds each of the
//! [`components`] to the declaration it signs.

use std::collections::BTreeMap;

use crate::declaration::{Envelope, Grants, Mode, World};
use crate::kernel::{Diagnostic, Status};
use crate::{Event, Name};

/// The kernel, on every host.
pub const KERNEL: &str = "kernel";

/// The database, on every host: its primary on the host with the role `database`, a follower on
/// a host with the role `replica`, and a client of the primary on any other.
pub const DATABASE: &str = "database";

/// Returns the name, world and grants of each native component.
///
/// The kernel reads `locket.declaration.v8` and publishes `locket.status.v5` and `locket.diagnostic.v3`.
pub fn components() -> [(Name, World, Grants); 2] {
    [
        (
            Name::from_static(KERNEL),
            kernel(),
            Grants {
                topics: BTreeMap::from([
                    (Envelope::TOPIC, Mode::Read),
                    (Status::TOPIC, Mode::Write),
                    (Diagnostic::TOPIC, Mode::Write),
                ]),
                ..Grants::default()
            },
        ),
        (Name::from_static(DATABASE), database(), Grants::default()),
    ]
}

include!(concat!(env!("OUT_DIR"), "/native.rs"));
