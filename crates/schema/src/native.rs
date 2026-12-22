//! The native components: their names, their worlds, and the requests they send
//! each other across hosts.
//!
//! A native component is code linked into the kernel, declared like any other component with
//! [`Source::Native`]. The `locket` command adds each of the [`components`] to the declaration it
//! signs.

use std::collections::BTreeMap;

use crate::declaration::{Component, Instance, Source, World};
use crate::{Interface, Name};

/// The kernel, on every host.
pub const KERNEL: Name = Name::from_static("kernel");

/// The database, on its one host, which every other calls.
pub const DATABASE: Name = Name::from_static("database");

/// The one door to native code, on every host: it runs any program of its host as `root`, and the
/// host's own login as a user.
pub const UNSAFE: Name = Name::from_static("unsafe");

/// Returns each native component by name, as a declaration lists it, with its world: `kernel` on
/// `hosts` and at the operator's site, `unsafe` on `hosts`, and `database` on the host `database`.
#[must_use]
pub fn components(hosts: &[Name], database: Option<&Name>) -> BTreeMap<Name, Component> {
    let native = |world: World| Component {
        instance: Instance {
            source: Source::Native,
            world,
            settings: BTreeMap::new(),
            memory: None,
        },
        hosts: Vec::new(),
        operator: false,
        hostnames: Vec::new(),
        sealed: BTreeMap::new(),
        topics: BTreeMap::new(),
    };
    let mut kernels = native(kernel());
    kernels.hosts = hosts.to_vec();
    kernels.operator = true;
    let mut unsafes = native(unsafe_());
    unsafes.hosts = hosts.to_vec();
    let mut databases = native(self::database());
    databases.hosts = database.cloned().into_iter().collect();
    BTreeMap::from([(KERNEL, kernels), (DATABASE, databases), (UNSAFE, unsafes)])
}

include!(concat!(env!("OUT_DIR"), "/native.rs"));
