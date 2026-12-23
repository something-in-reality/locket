//! The native components: code linked into the kernel, which the `locket` command adds to each
//! declaration.

use std::collections::BTreeMap;

use crate::declaration::{Component, Instance, Source, World};
use crate::{Interface, Name};

pub const KERNEL: Name = Name::from_static("kernel");

pub const DATABASE: Name = Name::from_static("database");

/// Runs any program of its host as `root`, and the host's own login as a user.
pub const UNSAFE: Name = Name::from_static("unsafe");

/// Returns each native component as a declaration lists it.
#[must_use]
pub fn components(hosts: &[Name], database: &Name) -> BTreeMap<Name, Component> {
    let native = |world: World| Component {
        instance: Instance {
            source: Source::Native,
            world,
            settings: BTreeMap::new(),
            memory: None,
        },
        hosts: Vec::new(),
        hostnames: Vec::new(),
        sealed: BTreeMap::new(),
        topics: BTreeMap::new(),
    };
    let mut kernels = native(kernel());
    kernels.hosts = hosts.to_vec();
    let mut unsafes = native(unsafe_());
    unsafes.hosts = hosts.to_vec();
    let mut databases = native(self::database());
    databases.hosts = vec![database.clone()];
    BTreeMap::from([(KERNEL, kernels), (DATABASE, databases), (UNSAFE, unsafes)])
}

include!(concat!(env!("OUT_DIR"), "/native.rs"));
