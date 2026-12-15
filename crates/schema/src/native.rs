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
use crate::interface;
use crate::kernel::{Declare, Diagnostic, Status};
use crate::shell::Open;
use crate::{Event, Name};

/// The kernel, on every host.
pub const KERNEL: &str = "kernel";

/// The database, on every host: a member of its Raft group on a host with the role `database`
/// or `replica`, and a client of the members on any other.
pub const DATABASE: &str = "database";

/// The programs of the host, on every host.
pub const PROC: &str = "proc";

/// The remote shell, on every host.
pub const SHELL: &str = "shell";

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
pub fn components() -> [(Name, World, Grants); 4] {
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
        (Name::from_static(DATABASE), database(), Grants::default()),
        (Name::from_static(PROC), proc(), Grants::default()),
        (Name::from_static(SHELL), shell(), Grants::default()),
    ]
}

/// Returns the kernel's world: it reads `locket:declaration`, publishes `locket:status` and
/// `locket:diagnostic`, handles and sends [`Declare`], and serves each component its identity.
pub fn kernel() -> World {
    world(
        &[interface::DATABASE, Declare::INTERFACE],
        &[Declare::INTERFACE, interface::IDENTITY],
    )
}

/// Returns the world of `database`: it serves the database's operations, and sends and handles
/// the requests between its instances.
pub fn database() -> World {
    world(&[interface::PEER], &[interface::DATABASE, interface::PEER])
}

/// Returns the world of `proc`: it runs the programs of the host.
pub fn proc() -> World {
    world(&[], &[interface::PROC])
}

/// Returns the world of `shell`: it handles [`Open`].
pub fn shell() -> World {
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
