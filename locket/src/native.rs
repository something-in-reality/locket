//! The native components: their names, their worlds, and the requests they send each other across
//! hosts.
//!
//! A native component is code linked into the kernel, stated in the declaration like any other
//! with [`Source::Native`](crate::declaration::Source::Native). The `locket` command adds each of
//! [`components`] to the declaration it signs.

use postcard_schema::Schema;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::declaration::World;
use crate::interface::{
    BLOBSTORE, BLOBSTORE_CONTAINER, BLOBSTORE_TYPES, BUCKET, COMPONENT_TYPES, DEPLOY, DNS,
    KEYVALUE_ATOMICS, KEYVALUE_BATCH, KEYVALUE_STORE, KEYVALUE_WATCHER, MACHINE,
    MESSAGING_INCOMING_HANDLER, MESSAGING_PRODUCER, MESSAGING_TYPES,
};
use crate::kernel::Declare;
use crate::ssh::Session;

/// The kernel, on every host.
pub const KERNEL: &str = "kernel";

/// The ordered record of events, on the store hosts.
pub const LOG: &str = "log";

/// The store of blobs, on every host.
pub const BLOB: &str = "blob";

/// The programs of the host, on every host.
pub const PROC: &str = "proc";

/// The remote shell, on every host.
pub const SSH: &str = "ssh";

/// The command's own requests, on the host it runs on.
pub const LOCKET: &str = "locket";

/// A request a native component sends another across hosts, and the type of its response.
///
/// Its value crosses as postcard; a stream it carries each way is the wire's.
pub trait Request: Serialize + DeserializeOwned + Schema {
    /// The interface whose handler takes the request, as a world names it:
    /// `locket:kernel/kernel@1.0.0`.
    const INTERFACE: &'static str;
    /// What the handler answers.
    type Response: Serialize + DeserializeOwned + Schema;
}

/// Returns each native component's name and world.
pub fn components() -> [(&'static str, World); 6] {
    [
        (KERNEL, kernel()),
        (LOG, log()),
        (BLOB, blob()),
        (PROC, proc()),
        (SSH, ssh()),
        (LOCKET, locket()),
    ]
}

/// Returns the kernel's world: it reads and watches `locket:declaration`, publishes
/// `locket:status` and `locket:diagnostic`, handles and sends [`Declare`], and serves the types
/// every interface between components shares.
pub fn kernel() -> World {
    world(
        &[KEYVALUE_STORE, MESSAGING_PRODUCER, Declare::INTERFACE],
        &[KEYVALUE_WATCHER, COMPONENT_TYPES, Declare::INTERFACE],
    )
}

/// Returns `log`'s world: it serves the topics as buckets and as messages, and tells each
/// watcher and consumer their events.
pub fn log() -> World {
    world(
        &[KEYVALUE_WATCHER, MESSAGING_INCOMING_HANDLER],
        &[KEYVALUE_STORE, KEYVALUE_ATOMICS, KEYVALUE_BATCH, MESSAGING_TYPES, MESSAGING_PRODUCER],
    )
}

/// Returns `blob`'s world: it serves containers, whose objects are events of their topics.
pub fn blob() -> World {
    world(&[KEYVALUE_STORE], &[BLOBSTORE_TYPES, BLOBSTORE_CONTAINER, BLOBSTORE])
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
/// publishes the declaration, and reads and watches the topics it renders.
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
        &[KEYVALUE_WATCHER],
    )
}

/// Returns the world that imports `imports` and exports `exports`.
fn world(imports: &[&str], exports: &[&str]) -> World {
    let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
    World { imports: names(imports), exports: names(exports) }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::Hash;
    use crate::blob::Object;
    use crate::declaration::{Component, Declaration, Grants, Host, Platform, Source};

    fn component(source: Source, world: World) -> Component {
        Component {
            source,
            world,
            hosts: vec!["exeter".into()],
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 20,
        }
    }

    #[test]
    fn native_imports_are_served_beside_deploy_the_providers_and_a_consumer() {
        let mut components: BTreeMap<String, Component> = components()
            .into_iter()
            .map(|(name, world)| (name.into(), component(Source::Native, world)))
            .collect();
        let wasm = Source::Blob(Object { hash: Hash([0; 32]), size: 0 });
        let wasm_components: [(&str, &[&str], &[&str]); 4] = [
            ("deploy", &[COMPONENT_TYPES, crate::interface::PROC], &[DEPLOY]),
            ("cloudflare", &[COMPONENT_TYPES], &[DNS, BUCKET]),
            ("google-cloud", &[COMPONENT_TYPES], &[MACHINE, BUCKET]),
            ("resend", &[], &[MESSAGING_INCOMING_HANDLER]),
        ];
        for (name, imports, exports) in wasm_components {
            components.insert(name.into(), component(wasm.clone(), world(imports, exports)));
        }
        let host = Host { id: [0; 32], platform: Platform::Aarch64Linux, system: None, machine: None };
        let declaration = Declaration {
            locket: "home".into(),
            serial: 1,
            hosts: [("exeter".into(), host)].into(),
            components,
            topics: crate::keep().iter().map(|&(topic, keep)| (topic.into(), keep)).collect(),
            issuer: None,
        };
        assert_eq!(declaration.problems(), Vec::new());
        assert_eq!(declaration.stores(), ["exeter"]);
    }
}
