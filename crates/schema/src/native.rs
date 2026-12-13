//! The native components: their names, their worlds, their grants, and the requests they send
//! each other across hosts.
//!
//! A native component is code linked into the kernel, declared like any other component with
//! [`Source::Native`](crate::declaration::Source::Native). The `locket` command adds each of the
//! [`components`] to the declaration it signs.

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::declaration::{Grants, Mode, Signed, World};
use crate::interface::{BLOBSTORE, BLOBSTORE_CONTAINER, BLOBSTORE_TYPES, IDENTITY};
use crate::kernel::{Declare, Diagnostic, Status};
use crate::ssh::Open;
use crate::{Event, Name, TopicName};

/// The kernel, on every host.
pub const KERNEL: &str = "kernel";

/// The ordered record of events, on every host: a client on every host, and the store on the
/// store hosts.
pub const LOG: &str = "log";

/// The objects, on every host: a host with the role `object` stores the content referenced by
/// the log, and any other host reads and writes content through such a host.
pub const OBJECT: &str = "object";

/// The programs of the host, on every host.
pub const PROC: &str = "proc";

/// The remote shell, on every host.
pub const SSH: &str = "ssh";

/// A request that one native component sends another, and the type of its response: a call to
/// one function of an interface.
///
/// Its value is sent as postcard; a stream it carries in either direction uses the wire format.
pub trait Request: Serialize + DeserializeOwned + Schema + Send + 'static {
    /// The interface whose handler receives the request, as a world names it, such as
    /// `locket:kernel/kernel@2.0.0`.
    const INTERFACE: &'static str;
    /// The function of the interface that the request calls.
    const FUNCTION: &'static str;
    /// The handler's response.
    type Response: Serialize + DeserializeOwned + Schema + Send + 'static;
}

/// Returns the name, world and grants of each native component.
///
/// The kernel reads `locket:declaration` and publishes `locket:status` and `locket:diagnostic`.
/// `object` reads each of `containers`.
pub fn components<'a>(
    containers: impl IntoIterator<Item = &'a TopicName>,
) -> [(Name, World, Grants); 5] {
    let read = containers
        .into_iter()
        .map(|container| (container.clone(), Mode::Read))
        .collect();
    [
        (
            Name::from_static(KERNEL),
            kernel(),
            Grants {
                topics: BTreeMap::from([
                    (Signed::TOPIC, Mode::Read),
                    (Status::TOPIC, Mode::Write),
                    (Diagnostic::TOPIC, Mode::Write),
                ]),
                ..Grants::default()
            },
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

/// Returns the kernel's world: it reads `locket:declaration`, publishes `locket:status` and
/// `locket:diagnostic`, handles and sends [`Declare`], and serves each component its identity.
pub fn kernel() -> World {
    world(
        &[crate::interface::LOG, Declare::INTERFACE],
        &[Declare::INTERFACE, IDENTITY],
    )
}

/// Returns the world of `log`: it serves the log's two operations, `append` and `subscribe`.
pub fn log() -> World {
    world(&[], &[crate::interface::LOG])
}

/// Returns the world of `object`: it serves containers, whose objects are events of their
/// topics, and reads and writes content through `object` on a host with the role `object`.
pub fn object() -> World {
    world(
        &[crate::interface::LOG, crate::object::INTERFACE],
        &[
            BLOBSTORE_TYPES,
            BLOBSTORE_CONTAINER,
            BLOBSTORE,
            crate::object::INTERFACE,
        ],
    )
}

/// Returns the world of `proc`: it runs the programs of the host.
pub fn proc() -> World {
    world(&[], &[crate::interface::PROC])
}

/// Returns the world of `ssh`: it handles [`Open`].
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
